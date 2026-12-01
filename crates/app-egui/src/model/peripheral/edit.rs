//! Peripheral profile and beacon editing model:
//! factories, normalization, validation and the beacon / iBeacon helpers. Semantics: contract types
//! `PeripheralProfile` / `PeripheralResponder` / `BeaconConfig`; backend behaviour ARCHITECTURE §3.5.
//!
//! Like the macro editor, the profile editor works on a draft whose responder delay is a plain
//! `f64` ([`ProfileDraft`]), so a negative or fractional delay is a validation issue instead of
//! an unrepresentable value. [`to_profile`] converts a validated draft to the contract type.

use ble_core::types::{
    BeaconConfig, PeripheralCharProperty, PeripheralCharacteristic, PeripheralProfile,
    PeripheralResponder, PeripheralService, ResponderResponse,
};

use crate::model::editor::byte_pattern::parse_byte_pattern;
use crate::model::editor::hex_input::{hex_issue_code, normalize_hex, try_normalize_hex};
use crate::model::editor::issues::Issue;
use crate::model::editor::uuid_input::{
    UuidInputError, new_id, normalize_uuid_input, parse_uuid_input, random_uuid128,
};
use crate::names::uuid16;

/// Property order of the editor (and of normalized profiles).
pub const PERIPHERAL_PROPERTIES: [PeripheralCharProperty; 5] = [
    PeripheralCharProperty::Read,
    PeripheralCharProperty::Write,
    PeripheralCharProperty::WriteWithoutResponse,
    PeripheralCharProperty::Notify,
    PeripheralCharProperty::Indicate,
];

/// 16-bit SIG services the OS reserves for itself; registration is likely refused (ARCHITECTURE §3.5).
const OS_RESERVED_SERVICES: [u16; 3] = [0x1800, 0x1801, 0x1812];

pub const MAX_DELAY_MS: f64 = 600_000.0;

/// A responder rule being edited (`PeripheralResponder` with a plain-number delay).
#[derive(Debug, Clone, PartialEq)]
pub struct ResponderDraft {
    pub on_write_char: String,
    pub r#match: Option<String>,
    pub notify_char: String,
    pub response: ResponderResponse,
    pub delay_ms: f64,
}

/// A profile being edited.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileDraft {
    pub id: String,
    pub name: String,
    pub services: Vec<PeripheralService>,
    pub responders: Vec<ResponderDraft>,
    pub connectable: bool,
    pub discoverable: bool,
}

impl From<&PeripheralResponder> for ResponderDraft {
    fn from(r: &PeripheralResponder) -> ResponderDraft {
        ResponderDraft {
            on_write_char: r.on_write_char.clone(),
            r#match: r.r#match.clone(),
            notify_char: r.notify_char.clone(),
            response: r.response.clone(),
            delay_ms: r.delay_ms as f64,
        }
    }
}

impl From<&PeripheralProfile> for ProfileDraft {
    fn from(p: &PeripheralProfile) -> ProfileDraft {
        ProfileDraft {
            id: p.id.clone(),
            name: p.name.clone(),
            services: p.services.clone(),
            responders: p.responders.iter().map(ResponderDraft::from).collect(),
            connectable: p.connectable,
            discoverable: p.discoverable,
        }
    }
}

/// The contract profile of a (validated) draft. Fails only on a delay that is not a
/// non-negative integer.
pub fn to_profile(d: &ProfileDraft) -> Result<PeripheralProfile, String> {
    let responders = d
        .responders
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let ms = r.delay_ms;
            if !ms.is_finite() || ms < 0.0 || ms.fract() != 0.0 || ms > u64::MAX as f64 {
                return Err(format!("responder {}: invalid delay {ms}", i + 1));
            }
            Ok(PeripheralResponder {
                on_write_char: r.on_write_char.clone(),
                r#match: r.r#match.clone(),
                notify_char: r.notify_char.clone(),
                response: r.response.clone(),
                delay_ms: ms as u64,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(PeripheralProfile {
        id: d.id.clone(),
        name: d.name.clone(),
        services: d.services.clone(),
        responders,
        connectable: d.connectable,
        discoverable: d.discoverable,
    })
}

// ───────────────────────────── factories ─────────────────────────────

pub fn new_characteristic() -> PeripheralCharacteristic {
    PeripheralCharacteristic {
        uuid: random_uuid128(),
        properties: vec![
            PeripheralCharProperty::Read,
            PeripheralCharProperty::Write,
            PeripheralCharProperty::Notify,
        ],
        initial_value: String::new(),
        user_description: None,
    }
}

pub fn new_service() -> PeripheralService {
    PeripheralService {
        uuid: random_uuid128(),
        characteristics: vec![new_characteristic()],
    }
}

pub fn new_profile(name: &str) -> ProfileDraft {
    ProfileDraft {
        id: new_id(),
        name: name.to_owned(),
        services: vec![new_service()],
        responders: Vec::new(),
        connectable: true,
        discoverable: true,
    }
}

/// Copy with a fresh id (names are chosen by the caller).
pub fn duplicate_profile(p: &ProfileDraft, name: &str) -> ProfileDraft {
    ProfileDraft {
        id: new_id(),
        name: name.to_owned(),
        ..p.clone()
    }
}

pub fn is_writable(c: &PeripheralCharacteristic) -> bool {
    c.properties.contains(&PeripheralCharProperty::Write)
        || c.properties
            .contains(&PeripheralCharProperty::WriteWithoutResponse)
}

pub fn is_notifiable(c: &PeripheralCharacteristic) -> bool {
    c.properties.contains(&PeripheralCharProperty::Notify)
        || c.properties.contains(&PeripheralCharProperty::Indicate)
}

/// A rule from the first writable to the first notifiable characteristic, echoing.
pub fn new_responder(p: &ProfileDraft) -> ResponderDraft {
    let chars: Vec<&PeripheralCharacteristic> =
        p.services.iter().flat_map(|s| &s.characteristics).collect();
    let pick = |f: fn(&PeripheralCharacteristic) -> bool| {
        chars
            .iter()
            .find(|c| f(c))
            .map(|c| c.uuid.clone())
            .unwrap_or_default()
    };
    ResponderDraft {
        on_write_char: pick(is_writable),
        r#match: None,
        notify_char: pick(is_notifiable),
        response: ResponderResponse::Echo,
        delay_ms: 0.0,
    }
}

/// All characteristics of a profile with their service UUID.
pub fn profile_characteristics(
    services: &[PeripheralService],
) -> Vec<(&str, &PeripheralCharacteristic)> {
    services
        .iter()
        .flat_map(|s| s.characteristics.iter().map(move |c| (s.uuid.as_str(), c)))
        .collect()
}

/// The first characteristic whose UUID equals `uuid` (canonical comparison).
pub fn find_characteristic<'a>(
    services: &'a [PeripheralService],
    uuid: &str,
) -> Option<&'a PeripheralCharacteristic> {
    let want = normalize_uuid_input(uuid)?;
    services
        .iter()
        .flat_map(|s| &s.characteristics)
        .find(|c| normalize_uuid_input(&c.uuid).as_deref() == Some(want.as_str()))
}

// ───────────────────────────── normalization ─────────────────────────────

/// Canonical form sent to the backend: UUIDs lowercase 36 chars, HEX uppercase compact, empty
/// pattern → `None`. Fields that do not parse are left as typed (validation reports them).
pub fn normalize_profile(p: &ProfileDraft) -> ProfileDraft {
    let uuid = |u: &str| normalize_uuid_input(u).unwrap_or_else(|| u.to_owned());
    let hex = |h: &str| try_normalize_hex(h).unwrap_or_else(|| h.to_owned());
    ProfileDraft {
        id: p.id.clone(),
        name: p.name.trim().to_owned(),
        services: p
            .services
            .iter()
            .map(|s| PeripheralService {
                uuid: uuid(&s.uuid),
                characteristics: s
                    .characteristics
                    .iter()
                    .map(|c| PeripheralCharacteristic {
                        uuid: uuid(&c.uuid),
                        properties: PERIPHERAL_PROPERTIES
                            .into_iter()
                            .filter(|x| c.properties.contains(x))
                            .collect(),
                        initial_value: hex(&c.initial_value),
                        user_description: c
                            .user_description
                            .as_deref()
                            .map(str::trim)
                            .filter(|d| !d.is_empty())
                            .map(str::to_owned),
                    })
                    .collect(),
            })
            .collect(),
        responders: p
            .responders
            .iter()
            .map(|r| {
                let pattern = r.r#match.as_deref().map(str::trim).unwrap_or("");
                let r#match = if pattern.is_empty() {
                    None
                } else {
                    Some(
                        parse_byte_pattern(pattern)
                            .map(|p| p.to_string())
                            .unwrap_or_else(|_| pattern.to_owned()),
                    )
                };
                ResponderDraft {
                    on_write_char: uuid(&r.on_write_char),
                    r#match,
                    notify_char: uuid(&r.notify_char),
                    response: match &r.response {
                        ResponderResponse::Fixed { value } => {
                            ResponderResponse::Fixed { value: hex(value) }
                        }
                        ResponderResponse::Echo => ResponderResponse::Echo,
                    },
                    delay_ms: r.delay_ms,
                }
            })
            .collect(),
        connectable: p.connectable,
        discoverable: p.discoverable,
    }
}

// ───────────────────────────── validation ─────────────────────────────

fn uuid_issue_code(text: &str) -> Option<&'static str> {
    match parse_uuid_input(text) {
        Ok(_) => None,
        Err(UuidInputError::Empty) => Some("uuidEmpty"),
        Err(UuidInputError::Invalid) => Some("uuidInvalid"),
    }
}

/// Issues of a profile draft (codes are `peripheral.issue.<code>`).
pub fn validate_profile(p: &ProfileDraft) -> Vec<Issue> {
    let mut out = Vec::new();
    if p.name.trim().is_empty() {
        out.push(Issue::error("name", "nameEmpty"));
    }
    if p.services.is_empty() {
        out.push(Issue::error("services", "noServices"));
    }

    let mut seen_services: Vec<String> = Vec::new();
    let mut seen_chars: Vec<String> = Vec::new();
    for (si, s) in p.services.iter().enumerate() {
        let sp = format!("services.{si}");
        match uuid_issue_code(&s.uuid) {
            Some(code) => out.push(Issue::error(format!("{sp}.uuid"), code)),
            None => {
                let u = normalize_uuid_input(&s.uuid).unwrap_or_default();
                if seen_services.contains(&u) {
                    out.push(Issue::error(format!("{sp}.uuid"), "serviceUuidDuplicate"));
                }
                if uuid16(&u).is_some_and(|n| OS_RESERVED_SERVICES.contains(&n)) {
                    out.push(Issue::warn(format!("{sp}.uuid"), "serviceReserved"));
                }
                seen_services.push(u);
            }
        }
        if s.characteristics.is_empty() {
            out.push(Issue::warn(format!("{sp}.characteristics"), "serviceEmpty"));
        }
        for (ci, c) in s.characteristics.iter().enumerate() {
            let cp = format!("{sp}.characteristics.{ci}");
            match uuid_issue_code(&c.uuid) {
                Some(code) => out.push(Issue::error(format!("{cp}.uuid"), code)),
                None => {
                    let u = normalize_uuid_input(&c.uuid).unwrap_or_default();
                    // Peripheral identifies characteristics by UUID only (a contract type limitation).
                    if seen_chars.contains(&u) {
                        out.push(Issue::warn(format!("{cp}.uuid"), "charUuidDuplicate"));
                    } else {
                        seen_chars.push(u);
                    }
                }
            }
            if c.properties.is_empty() {
                out.push(Issue::error(format!("{cp}.properties"), "charNoProperties"));
            }
            if let Some(code) = hex_issue_code(&c.initial_value) {
                out.push(Issue::error(format!("{cp}.initialValue"), code));
            }
        }
    }

    for (ri, r) in p.responders.iter().enumerate() {
        let rp = format!("responders.{ri}");
        match find_characteristic(&p.services, &r.on_write_char) {
            None => out.push(Issue::error(
                format!("{rp}.onWriteChar"),
                "writeCharMissing",
            )),
            Some(w) if !is_writable(w) => {
                out.push(Issue::warn(
                    format!("{rp}.onWriteChar"),
                    "writeCharNotWritable",
                ));
            }
            Some(_) => {}
        }
        match find_characteristic(&p.services, &r.notify_char) {
            None => out.push(Issue::error(
                format!("{rp}.notifyChar"),
                "notifyCharMissing",
            )),
            Some(n) if !is_notifiable(n) => {
                out.push(Issue::warn(
                    format!("{rp}.notifyChar"),
                    "notifyCharNotNotifiable",
                ));
            }
            Some(_) => {}
        }
        if let Some(m) = r.r#match.as_deref().filter(|m| !m.trim().is_empty())
            && let Err(code) = parse_byte_pattern(m)
        {
            out.push(Issue::error(format!("{rp}.match"), code.issue_code()));
        }
        if let ResponderResponse::Fixed { value } = &r.response {
            match normalize_hex(value) {
                Err(e) => out.push(Issue::error(format!("{rp}.fixed"), e.code())),
                Ok(v) if v.is_empty() => {
                    out.push(Issue::warn(format!("{rp}.fixed"), "fixedValueEmpty"));
                }
                Ok(_) => {}
            }
        }
        let d = r.delay_ms;
        if !d.is_finite() || d.fract() != 0.0 || d < 0.0 {
            out.push(Issue::error(format!("{rp}.delayMs"), "delayInvalid"));
        } else if d > MAX_DELAY_MS {
            out.push(Issue::warn(format!("{rp}.delayMs"), "delayLong"));
        }
    }
    out
}

// ───────────────────────────── beacon ─────────────────────────────

/// Soft limit: legacy advertising leaves about 24-27 bytes for manufacturer data.
pub const BEACON_SOFT_LIMIT_BYTES: usize = 24;
pub const BEACON_MAX_BYTES: usize = 255;
pub const APPLE_COMPANY_ID: u16 = 0x004C;

/// `"004C"` / `"0x4c"` → 76. HEX only, 1-4 digits.
pub fn parse_company_id(text: &str) -> Option<u16> {
    let s = text.trim();
    let digits = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(digits, 16).ok()
}

pub fn format_company_id(id: u16) -> String {
    format!("{id:04X}")
}

/// Issues of the beacon form (codes are `peripheral.issue.<code>`).
pub fn validate_beacon(company_id_text: &str, data_text: &str) -> Vec<Issue> {
    let mut out = Vec::new();
    if parse_company_id(company_id_text).is_none() {
        out.push(Issue::error("companyId", "companyInvalid"));
    }
    match normalize_hex(data_text) {
        Err(e) => out.push(Issue::error("data", e.code())),
        Ok(hex) => {
            let bytes = hex.len() / 2;
            if bytes > BEACON_MAX_BYTES {
                out.push(Issue::error("data", "dataTooLong"));
            } else if bytes > BEACON_SOFT_LIMIT_BYTES {
                out.push(
                    Issue::warn("data", "dataLong")
                        .with_param("bytes", bytes)
                        .with_param("limit", BEACON_SOFT_LIMIT_BYTES),
                );
            }
        }
    }
    out
}

pub fn to_beacon_config(company_id_text: &str, data_text: &str) -> Option<BeaconConfig> {
    Some(BeaconConfig {
        company_id: parse_company_id(company_id_text)?,
        data: try_normalize_hex(data_text)?,
    })
}

/// iBeacon helper input; numbers as typed (`None` = empty field).
#[derive(Debug, Clone, PartialEq)]
pub struct IBeaconInput {
    pub uuid: String,
    pub major: Option<f64>,
    pub minor: Option<f64>,
    /// Calibrated RSSI at 1 m (signed byte, typically -59).
    pub measured_power: Option<f64>,
}

/// Which iBeacon field is invalid (`uuid` / `major` / …).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IBeaconError {
    Uuid,
    Major,
    Minor,
    Power,
}

fn int_in(v: Option<f64>, lo: f64, hi: f64) -> Option<i64> {
    let v = v?;
    (v.is_finite() && v.fract() == 0.0 && (lo..=hi).contains(&v)).then_some(v as i64)
}

/// iBeacon manufacturer data (after the 0x004C company ID):
/// `02 15 <uuid:16> <major:2 BE> <minor:2 BE> <measured power:1 signed>`.
pub fn build_ibeacon_data(i: &IBeaconInput) -> Result<(u16, String), IBeaconError> {
    // iBeacon needs a full 128-bit UUID (a 16-bit short form would silently expand).
    let digits: String = i
        .uuid
        .chars()
        .filter(|c| !matches!(c, '{' | '}' | '-') && !c.is_whitespace())
        .collect();
    let uuid = if digits.len() == 32 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        normalize_uuid_input(&digits)
    } else {
        None
    };
    let uuid = uuid.ok_or(IBeaconError::Uuid)?;
    let major = int_in(i.major, 0.0, 65535.0).ok_or(IBeaconError::Major)?;
    let minor = int_in(i.minor, 0.0, 65535.0).ok_or(IBeaconError::Minor)?;
    let power = int_in(i.measured_power, -128.0, 127.0).ok_or(IBeaconError::Power)?;
    let mut data = String::from("0215");
    data.push_str(&uuid.replace('-', "").to_uppercase());
    data.push_str(&format!(
        "{:04X}{:04X}{:02X}",
        major,
        minor,
        (power as i8) as u8
    ));
    Ok((APPLE_COMPANY_ID, data))
}

#[cfg(test)]
mod tests;
