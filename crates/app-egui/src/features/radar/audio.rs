//! Finder audio cue (ARCHITECTURE §6.1) without an audio library: the
//! ALSA / PulseAudio client libraries are LGPL.
//!
//! - The tone is generated here: a 45 ms sine (5 ms attack, 15 ms release, 10 ms tail of
//!   silence) as a 16-bit mono WAV image.
//! - Windows: `PlaySoundW(SND_MEMORY | SND_ASYNC)` with the in-memory WAV.
//! - Linux: the first of `pw-play`, `paplay`, `aplay` found in `PATH` runs as a separate process
//!   per beep and gets the WAV on its standard input. None found (or the player keeps failing)
//!   → silent, one warning in the diagnostic log and one toast per session.
//!
//! The pattern comes from [`beep_params`](crate::model::radar::finder::beep_params) (unit
//! tested). A beeper thread polls every 40 ms, so a change in signal strength
//! takes effect at once instead of after the previous (up to 2 s) interval. The UI feeds the
//! current pattern every frame it draws the finder; a pattern older than [`STALE`] is treated
//! as silence (window minimised, tab gone without a frame), so the beeper never keeps beeping
//! on old data.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::model::radar::finder::{BEEP_LENGTH_MS, BeepParams};

const POLL: Duration = Duration::from_millis(40);
/// A fed pattern older than this is ignored (the finder is drawn at least every 500 ms).
const STALE: Duration = Duration::from_millis(1500);
pub const SAMPLE_RATE: u32 = 48_000;
const ATTACK_S: f64 = 0.005;
const RELEASE_S: f64 = 0.015;
/// Silence after the tone (`osc.stop(t + len + 0.01)`).
const TAIL_S: f64 = 0.010;

/// Set once a "no sound" toast was handed to the UI (one per session).
static TOASTED: AtomicBool = AtomicBool::new(false);

/// A 16-bit mono PCM WAV image of one beep.
pub fn beep_wav(freq_hz: f64, gain: f64, sample_rate: u32) -> Vec<u8> {
    let len_s = BEEP_LENGTH_MS / 1000.0;
    let rate = f64::from(sample_rate);
    let n = ((len_s + TAIL_S) * rate).round() as usize;
    let gain = gain.clamp(0.0, 1.0);
    let data_len = (n * 2) as u32;
    let mut out = Vec::with_capacity(44 + n * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..n {
        let t = i as f64 / rate;
        let env = if t < ATTACK_S {
            t / ATTACK_S
        } else if t < len_s - RELEASE_S {
            1.0
        } else if t < len_s {
            (len_s - t) / RELEASE_S
        } else {
            0.0
        };
        let s = (std::f64::consts::TAU * freq_hz * t).sin() * gain * env;
        let v = (s * f64::from(i16::MAX)).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// WAV images by (frequency, gain). Only a handful exist (2 pitches × 3 volumes); they are
/// leaked on purpose so Windows' asynchronous `PlaySoundW` can keep reading them.
type WavCache = Mutex<HashMap<(u64, u64), &'static [u8]>>;

fn cached_wav(freq_hz: f64, gain: f64) -> &'static [u8] {
    static CACHE: OnceLock<WavCache> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock();
    cache
        .entry((freq_hz.to_bits(), gain.to_bits()))
        .or_insert_with(|| Box::leak(beep_wav(freq_hz, gain, SAMPLE_RATE).into_boxed_slice()))
}

#[derive(Debug)]
struct State {
    params: Option<BeepParams>,
    gain: f64,
    fed_at: Instant,
    stop: bool,
    /// Why there is no sound (handed to the UI once for a toast).
    unavailable: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

/// Runs while the finder is visible with sound on. Dropping it stops the sound.
pub struct Beeper {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Beeper {
    pub fn start() -> Beeper {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                params: None,
                gain: 0.0,
                fed_at: Instant::now(),
                stop: false,
                unavailable: None,
            }),
            wake: Condvar::new(),
        });
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("finder-beep".into())
            .spawn(move || run(&worker));
        let thread = match thread {
            Ok(h) => Some(h),
            Err(e) => {
                tracing::warn!("finder sound: cannot start the beeper thread: {e}");
                shared.state.lock().unavailable = Some(format!("thread: {e}"));
                None
            }
        };
        Beeper { shared, thread }
    }

    /// Current pattern (`None` = silence) and peak gain. Call every frame the finder is drawn.
    pub fn feed(&self, params: Option<BeepParams>, gain: f64) {
        let mut s = self.shared.state.lock();
        s.params = params;
        s.gain = gain;
        s.fed_at = Instant::now();
    }

    /// The reason sound is unavailable, at most once per session (for a toast).
    pub fn take_unavailable(&self) -> Option<String> {
        let reason = self.shared.state.lock().unavailable.clone()?;
        (!TOASTED.swap(true, Ordering::Relaxed)).then_some(reason)
    }
}

impl Drop for Beeper {
    fn drop(&mut self) {
        self.shared.state.lock().stop = true;
        self.shared.wake.notify_all();
        if let Some(h) = self.thread.take()
            && h.join().is_err()
        {
            tracing::warn!("finder sound: beeper thread panicked");
        }
    }
}

/// Hands the first player failure to the UI (toast) without ending the sound: it only stops
/// after repeated failures ([`Output::unavailable`]).
fn report_first_failure(shared: &Shared, out: &mut Output) {
    if let Some(reason) = out.take_report() {
        shared.state.lock().unavailable.get_or_insert(reason);
    }
}

fn run(shared: &Shared) {
    let mut out = Output::new();
    if let Some(reason) = out.unavailable() {
        shared.state.lock().unavailable = Some(reason);
        return;
    }
    let mut last_beep: Option<Instant> = None;
    loop {
        let (params, gain) = {
            let mut s = shared.state.lock();
            if !s.stop {
                shared.wake.wait_for(&mut s, POLL);
            }
            if s.stop {
                break;
            }
            if s.fed_at.elapsed() > STALE {
                (None, 0.0)
            } else {
                (s.params, s.gain)
            }
        };
        out.reap();
        report_first_failure(shared, &mut out);
        if let Some(reason) = out.unavailable() {
            shared.state.lock().unavailable = Some(reason);
            break;
        }
        let Some(p) = params else { continue };
        if gain <= 0.0 {
            continue;
        }
        let due = last_beep.is_none_or(|t| t.elapsed().as_secs_f64() * 1000.0 >= p.interval_ms);
        if due {
            last_beep = Some(Instant::now());
            out.play(cached_wav(p.freq_hz, gain));
            report_first_failure(shared, &mut out);
        }
    }
    out.stop();
}

// ───────────────────────────── Windows ─────────────────────────────

#[cfg(windows)]
struct Output {
    failed: Option<String>,
}

#[cfg(windows)]
impl Output {
    fn new() -> Output {
        Output { failed: None }
    }

    fn unavailable(&self) -> Option<String> {
        self.failed.clone()
    }

    fn reap(&mut self) {}

    /// A PlaySoundW failure already ends the sound ([`Output::unavailable`]): nothing earlier
    /// to report.
    fn take_report(&mut self) -> Option<String> {
        None
    }

    fn play(&mut self, wav: &'static [u8]) {
        use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
        use windows::core::PCWSTR;
        // SAFETY: with SND_MEMORY the first argument points at a complete WAV image in memory.
        // The image is 'static (see `cached_wav`), so it outlives the asynchronous playback.
        let ok = unsafe {
            PlaySoundW(
                PCWSTR(wav.as_ptr().cast()),
                None,
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            )
        };
        if !ok.as_bool() {
            let e = windows::core::Error::from_thread();
            tracing::warn!("finder sound: PlaySoundW failed: {e}");
            self.failed = Some(format!("PlaySoundW failed: {e}"));
        }
    }

    fn stop(&mut self) {
        use windows::Win32::Media::Audio::{PlaySoundW, SND_FLAGS};
        use windows::core::PCWSTR;
        // SAFETY: a null sound name stops the sound currently playing; nothing is read.
        let _ = unsafe { PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0)) };
    }
}

// ───────────────────────────── Linux ─────────────────────────────

/// Players tried in order, with their arguments for "WAV on stdin".
#[cfg(target_os = "linux")]
pub const PLAYERS: [(&str, &[&str]); 3] = [
    ("pw-play", &["--media-role", "Notification", "-"]),
    ("paplay", &[]),
    ("aplay", &["-q", "-"]),
];

/// First of `names` that is an executable file in one of the `PATH` entries.
#[cfg(unix)]
pub fn find_in_path(
    path_var: &std::ffi::OsStr,
    names: &[&str],
) -> Option<(usize, std::path::PathBuf)> {
    use std::os::unix::fs::PermissionsExt;
    let dirs: Vec<std::path::PathBuf> = std::env::split_paths(path_var).collect();
    names.iter().enumerate().find_map(|(i, name)| {
        dirs.iter().find_map(|d| {
            let p = d.join(name);
            let meta = std::fs::metadata(&p).ok()?;
            (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some((i, p))
        })
    })
}

/// Consecutive player failures after which the finder stays silent for this session.
#[cfg(target_os = "linux")]
const MAX_FAILURES: u32 = 3;
/// Children still running after this are killed (a hung player must not pile up).
#[cfg(target_os = "linux")]
const CHILD_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const MAX_CHILDREN: usize = 4;

#[cfg(target_os = "linux")]
struct Output {
    player: Option<(&'static str, &'static [&'static str], std::path::PathBuf)>,
    children: Vec<(std::process::Child, Instant)>,
    failures: u32,
    /// Set after [`MAX_FAILURES`] failures in a row: the finder stays silent.
    failed: Option<String>,
    /// The first failure, until the UI took it for its (once per session) toast.
    report: Option<String>,
    reported: bool,
}

#[cfg(target_os = "linux")]
impl Output {
    fn new() -> Output {
        static FOUND: OnceLock<Option<(usize, std::path::PathBuf)>> = OnceLock::new();
        let found = FOUND.get_or_init(|| {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let names: Vec<&str> = PLAYERS.iter().map(|p| p.0).collect();
            let found = find_in_path(&path, &names);
            match &found {
                Some((_, p)) => tracing::info!("finder sound: using {}", p.display()),
                None => tracing::warn!(
                    "finder sound: none of pw-play, paplay, aplay found in PATH; the finder stays silent"
                ),
            }
            found
        });
        let (player, failed) = match found {
            Some((i, path)) => (Some((PLAYERS[*i].0, PLAYERS[*i].1, path.clone())), None),
            None => (
                None,
                Some("none of pw-play, paplay, aplay found in PATH".to_owned()),
            ),
        };
        Output {
            player,
            children: Vec::new(),
            failures: 0,
            failed,
            report: None,
            reported: false,
        }
    }

    fn unavailable(&self) -> Option<String> {
        self.failed.clone()
    }

    /// The first failure of this output, once (for the toast; sound keeps trying).
    fn take_report(&mut self) -> Option<String> {
        self.report.take()
    }

    /// Collects finished players; counts failures (an exit status other than 0).
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.children.len() {
            let (child, started) = &mut self.children[i];
            match child.try_wait() {
                Ok(None) if started.elapsed() > CHILD_TIMEOUT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    self.children.swap_remove(i);
                    self.failure("player did not finish within 2 s".to_owned());
                }
                Ok(None) => i += 1,
                Ok(Some(status)) => {
                    let (mut child, _) = self.children.swap_remove(i);
                    if status.success() {
                        self.failures = 0;
                    } else {
                        let mut err = String::new();
                        if let Some(mut e) = child.stderr.take() {
                            use std::io::Read;
                            let _ = e.read_to_string(&mut err);
                        }
                        let first = err.lines().next().unwrap_or("").trim().to_owned();
                        self.failure(format!("exited with {status}: {first}"));
                    }
                }
                Err(e) => {
                    self.children.swap_remove(i);
                    self.failure(format!("wait failed: {e}"));
                }
            }
        }
    }

    fn failure(&mut self, what: String) {
        let name = self.player.as_ref().map_or("player", |p| p.0);
        self.failures += 1;
        if self.failures == 1 {
            tracing::warn!("finder sound: {name} {what}");
        }
        if self.report.is_none() && !self.reported {
            self.reported = true;
            self.report = Some(format!("{name} {what}"));
        }
        if self.failures >= MAX_FAILURES && self.failed.is_none() {
            tracing::warn!(
                "finder sound: {name} failed {MAX_FAILURES} times in a row; the finder stays silent"
            );
            self.failed = Some(format!("{name} {what}"));
        }
    }

    fn play(&mut self, wav: &'static [u8]) {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let Some((_, args, path)) = &self.player else {
            return;
        };
        if self.children.len() >= MAX_CHILDREN {
            return; // previous beeps still playing (slow or hung player): skip this one
        }
        let spawned = Command::new(path)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        match spawned {
            Ok(mut child) => {
                // ~4.5 KB: fits in the pipe buffer, so this does not block.
                if let Some(mut stdin) = child.stdin.take()
                    && let Err(e) = stdin.write_all(wav)
                {
                    tracing::debug!("finder sound: writing to the player failed: {e}");
                }
                self.children.push((child, Instant::now()));
            }
            Err(e) => {
                self.failures = MAX_FAILURES - 1;
                self.failure(format!("could not be started: {e}"));
            }
        }
    }

    fn stop(&mut self) {
        for (mut c, _) in self.children.drain(..) {
            // Beeps are 55 ms; whatever still runs at close is cut short.
            if matches!(c.try_wait(), Ok(None)) {
                let _ = c.kill();
            }
            let _ = c.wait();
        }
    }
}

// ───────────────────────────── other OSes ─────────────────────────────

#[cfg(not(any(windows, target_os = "linux")))]
struct Output;

#[cfg(not(any(windows, target_os = "linux")))]
impl Output {
    fn new() -> Output {
        Output
    }
    fn unavailable(&self) -> Option<String> {
        Some("no sound output on this platform".to_owned())
    }
    fn take_report(&mut self) -> Option<String> {
        None
    }
    fn reap(&mut self) {}
    fn play(&mut self, _wav: &'static [u8]) {}
    fn stop(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
    }

    fn samples(wav: &[u8]) -> Vec<i16> {
        wav[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect()
    }

    #[test]
    fn wav_header_and_length() {
        let w = beep_wav(880.0, 0.1, 48_000);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32_at(&w, 4) as usize, w.len() - 8);
        assert_eq!(u32_at(&w, 24), 48_000);
        assert_eq!(&w[36..40], b"data");
        // 45 ms tone + 10 ms tail at 48 kHz, 2 bytes per sample
        assert_eq!(u32_at(&w, 40), 2640 * 2);
        assert_eq!(w.len(), 44 + 2640 * 2);
    }

    #[test]
    fn tone_has_the_envelope_gain_and_pitch() {
        let s = samples(&beep_wav(880.0, 0.1, 48_000));
        assert_eq!(s[0], 0, "starts silent (attack)");
        let peak = s.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        let expected = (0.1 * f64::from(i16::MAX)) as u16;
        assert!(peak <= expected + 1 && peak + 40 > expected, "peak {peak}");
        // the 10 ms tail is silent
        assert!(s[2160..].iter().all(|&v| v == 0));
        // ~880 Hz: count rising zero crossings over the 45 ms tone
        let crossings = s[..2160]
            .windows(2)
            .filter(|w| w[0] < 0 && w[1] >= 0)
            .count();
        assert!((38..=41).contains(&crossings), "{crossings}");
        // louder volume → larger peak
        let loud = samples(&beep_wav(880.0, 0.22, 48_000));
        assert!(loud.iter().map(|v| v.unsigned_abs()).max() > Some(peak));
    }

    #[test]
    fn cache_returns_the_same_image() {
        let a = cached_wav(880.0, 0.1);
        let b = cached_wav(880.0, 0.1);
        assert!(std::ptr::eq(a, b));
        assert_ne!(cached_wav(880.0 * 1.19, 0.1), a);
    }

    #[cfg(unix)]
    #[test]
    fn finds_the_first_player_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("app-egui-audio-test-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).expect("dir");
        std::fs::create_dir_all(&b).expect("dir");
        let exe = |p: std::path::PathBuf, mode: u32| {
            std::fs::write(&p, b"#!/bin/sh\n").expect("write");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).expect("chmod");
        };
        exe(a.join("aplay"), 0o755);
        exe(b.join("paplay"), 0o755);
        exe(a.join("pw-play"), 0o644); // not executable → skipped
        let path = std::env::join_paths([&a, &b]).expect("join");
        let names = ["pw-play", "paplay", "aplay"];
        assert_eq!(find_in_path(&path, &names), Some((1, b.join("paplay"))));
        assert_eq!(find_in_path(&path, &["aplay"]), Some((0, a.join("aplay"))));
        assert_eq!(find_in_path(&path, &["nothing"]), None);
        assert_eq!(find_in_path(std::ffi::OsStr::new(""), &names), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Linux: the first player failure is reported at once (toast), the sound only stops after
    /// `MAX_FAILURES` failures in a row, and a success resets the count.
    #[cfg(target_os = "linux")]
    #[test]
    fn first_failure_is_reported_and_three_in_a_row_stop() {
        let Some(false_bin) = ["/usr/bin/false", "/bin/false"]
            .into_iter()
            .map(std::path::PathBuf::from)
            .find(|p| p.is_file())
        else {
            return;
        };
        let mut out = Output {
            player: Some(("fake", &[], false_bin)),
            children: Vec::new(),
            failures: 0,
            failed: None,
            report: None,
            reported: false,
        };
        let wait_for_reap = |out: &mut Output| {
            let t0 = Instant::now();
            while !out.children.is_empty() {
                out.reap();
                assert!(t0.elapsed() < Duration::from_secs(5), "player never ended");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        out.play(&[0; 4]);
        wait_for_reap(&mut out);
        assert!(out.take_report().is_some(), "first failure is reported");
        assert!(out.unavailable().is_none(), "one failure does not stop it");
        out.play(&[0; 4]);
        wait_for_reap(&mut out);
        assert!(out.take_report().is_none(), "reported once per session");
        assert!(out.unavailable().is_none());
        out.play(&[0; 4]);
        wait_for_reap(&mut out);
        assert!(
            out.unavailable().is_some(),
            "third failure in a row stops it"
        );
    }
}
