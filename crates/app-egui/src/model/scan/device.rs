//! Per-address scan device record.
//!
//! A record is updated in place for every advertisement; reports are moved in (no copy of the
//! sections), and the merged view is recomputed only when the packet content changed.
//!
//! Merging: the latest primary advertisement and the latest scan response are kept separately;
//! the merged view (name, service UUIDs, manufacturer/service data, Tx power) is their union.
//! Names are sticky: once seen, a name is kept even if later packets omit it.

use std::cmp::Ordering;
use std::collections::VecDeque;

use ble_core::types::{AddressType, AdvReport, AdvSection, AdvType, ManufacturerData, ServiceData};

use super::beacon::{Beacon, beacon_reference_power, find_beacons};
use super::distance::{DEFAULT_REF_POWER, RefPower, reference_power};
use super::rssi::{RssiHistory, RssiSmoother, median};
use crate::names::{
    self, GattNameKind, ad_type, company_id_hex, company_name, member_uuid_owner, uuid16,
};

/// Primary-advertisement inter-arrival samples kept for the interval estimate.
const INTERVAL_WINDOW: usize = 16;
/// Gaps longer than this (ms) are not counted as an advertising interval.
const INTERVAL_MAX_MS: f64 = 10_240.0;

/// Origin of a device's manufacturer label.
/// - `CompanyId`: stated by the packet (Company Identifier of Manufacturer Specific Data).
/// - `ServiceData` / `ServiceUuid`: INFERRED — the SIG member company that owns a 16-bit UUID
///   the device advertises service data under / lists as a service. A hint only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManufacturerSource {
    CompanyId { company_id: u16, known: bool },
    ServiceData { uuid16: u16 },
    ServiceUuid { uuid16: u16 },
}

impl ManufacturerSource {
    pub fn is_inferred(self) -> bool {
        !matches!(self, ManufacturerSource::CompanyId { .. })
    }

    /// "0x004C" / "0xFE2C".
    pub fn hex(self) -> String {
        match self {
            ManufacturerSource::CompanyId { company_id, .. } => company_id_hex(company_id),
            ManufacturerSource::ServiceData { uuid16 }
            | ManufacturerSource::ServiceUuid { uuid16 } => uuid16_hex(uuid16),
        }
    }

    /// [`Self::hex`] plus, for a member-UUID source, the UUID's curated alias:
    /// "0xFEAA (Eddystone)". The manufacturer label itself stays the SIG member owner.
    pub fn detail(self) -> String {
        let hex = self.hex();
        match self {
            ManufacturerSource::CompanyId { .. } => hex,
            ManufacturerSource::ServiceData { uuid16 }
            | ManufacturerSource::ServiceUuid { uuid16 } => {
                let full = names::expand_uuid(&format!("{uuid16:04x}"));
                match full.and_then(|f| names::uuid_alias_name(&f, Some(GattNameKind::Service))) {
                    Some(alias) => format!("{hex} ({alias})"),
                    None => hex,
                }
            }
        }
    }
}

/// "0xFE2C" style label for a 16-bit UUID.
pub fn uuid16_hex(n: u16) -> String {
    format!("0x{n:04X}")
}

/// Manufacturer label for merged advertisement content. Manufacturer data wins (unknown IDs are
/// shown as hex); otherwise the first member-assigned 16-bit UUID with a known owner, service
/// data before the service UUID list.
pub fn resolve_manufacturer(
    manufacturer_data: &[ManufacturerData],
    service_data: &[ServiceData],
    service_uuids: &[String],
) -> Option<(String, ManufacturerSource)> {
    if let Some(first) = manufacturer_data.first() {
        let name = company_name(first.company_id);
        return Some((
            name.map(str::to_owned)
                .unwrap_or_else(|| company_id_hex(first.company_id)),
            ManufacturerSource::CompanyId {
                company_id: first.company_id,
                known: name.is_some(),
            },
        ));
    }
    let from_sd = service_data.iter().map(|s| (true, s.uuid.as_str()));
    let from_list = service_uuids.iter().map(|u| (false, u.as_str()));
    for (is_sd, uuid) in from_sd.chain(from_list) {
        let Some(n) = uuid16(uuid) else { continue };
        if let Some(owner) = member_uuid_owner(n) {
            let src = if is_sd {
                ManufacturerSource::ServiceData { uuid16: n }
            } else {
                ManufacturerSource::ServiceUuid { uuid16: n }
            };
            return Some((owner.to_owned(), src));
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Beacon,
    Connectable,
    Other,
}

#[derive(Debug, Clone)]
pub struct ScanDevice {
    pub address: String,
    pub address_type: AddressType,
    /// Merged local name (complete preferred over shortened), sticky.
    pub name: Option<String>,
    pub name_complete: bool,
    /// Last raw RSSI.
    pub rssi: i16,
    /// Median-of-5 → EMA(0.25) smoothed RSSI.
    pub rssi_smooth: f64,
    pub rssi_max: i16,
    pub tx_power: Option<i16>,
    pub connectable: bool,
    /// advType of the latest primary advertisement (`ScanResponse` never appears here).
    pub adv_type: AdvType,
    pub extended: bool,
    pub service_uuids: Vec<String>,
    pub manufacturer_data: Vec<ManufacturerData>,
    pub service_data: Vec<ServiceData>,
    /// Latest primary advertisement / scan response (raw sections + timestamp).
    pub adv: Option<AdvReport>,
    pub scan_response: Option<AdvReport>,
    pub first_seen: f64,
    pub last_seen: f64,
    /// All packets (advertisements + scan responses).
    pub adv_count: u64,
    pub scan_response_count: u64,
    /// Median primary advertising interval estimate (ms).
    pub interval_ms: Option<f64>,
    pub beacons: Vec<Beacon>,
    pub ref_power: RefPower,
    /// Company of the first manufacturer-data entry (name or "0x1234"); without manufacturer
    /// data the member company owning an advertised 16-bit UUID (inferred).
    pub manufacturer: Option<String>,
    pub manufacturer_source: Option<ManufacturerSource>,
    /// Bumped on every update.
    pub rev: u64,
    /// Bumped only when merged content (not RSSI) changes — cache key for decoding views.
    pub data_rev: u64,
    /// RSSI time series (raw + smoothed), 600 samples.
    pub history: RssiHistory,
    smoother: RssiSmoother,
    intervals: VecDeque<f64>,
    last_primary_ts: Option<f64>,
}

fn has_type(sections: &[AdvSection], t: u8) -> bool {
    sections.iter().any(|s| s.ad_type == t)
}

/// Same content as far as merging is concerned (sections signature + name + tx [+ type, conn.]).
fn same_content(a: &AdvReport, b: &AdvReport, primary: bool) -> bool {
    a.sections == b.sections
        && a.local_name == b.local_name
        && a.tx_power == b.tx_power
        && (!primary || (a.adv_type == b.adv_type && a.connectable == b.connectable))
}

impl ScanDevice {
    pub fn new(r: AdvReport) -> ScanDevice {
        ScanDevice::with_history(r, RssiHistory::default())
    }

    pub fn with_history(r: AdvReport, history: RssiHistory) -> ScanDevice {
        let mut smoother = RssiSmoother::default();
        let smooth = smoother.push(f64::from(r.rssi));
        let mut d = ScanDevice {
            address: r.address.clone(),
            address_type: r.address_type,
            name: None,
            name_complete: false,
            rssi: r.rssi,
            rssi_smooth: smooth,
            rssi_max: r.rssi,
            tx_power: None,
            connectable: r.connectable,
            adv_type: if r.adv_type == AdvType::ScanResponse {
                AdvType::Unknown
            } else {
                r.adv_type
            },
            extended: r.adv_type == AdvType::Extended,
            service_uuids: vec![],
            manufacturer_data: vec![],
            service_data: vec![],
            adv: None,
            scan_response: None,
            first_seen: r.ts_ms,
            last_seen: r.ts_ms,
            adv_count: 1,
            scan_response_count: 0,
            interval_ms: None,
            beacons: vec![],
            ref_power: reference_power(None, None, DEFAULT_REF_POWER),
            manufacturer: None,
            manufacturer_source: None,
            rev: 0,
            data_rev: 0,
            history,
            smoother,
            intervals: VecDeque::with_capacity(INTERVAL_WINDOW + 1),
            last_primary_ts: None,
        };
        d.history.push(r.ts_ms, f64::from(r.rssi), smooth);
        d.store_packet(r);
        d.remerge();
        d
    }

    /// Applies one report (same address). Returns true if merged content changed.
    pub fn apply(&mut self, r: AdvReport) -> bool {
        self.adv_count += 1;
        self.rssi = r.rssi;
        self.rssi_max = self.rssi_max.max(r.rssi);
        self.rssi_smooth = self.smoother.push(f64::from(r.rssi));
        self.history
            .push(r.ts_ms, f64::from(r.rssi), self.rssi_smooth);
        if r.ts_ms > self.last_seen {
            self.last_seen = r.ts_ms;
        }
        if r.address_type != AddressType::Unknown {
            self.address_type = r.address_type;
        }
        self.rev += 1;
        let changed = self.store_packet(r);
        if changed {
            self.remerge();
        }
        changed
    }

    /// Stores the packet as latest adv / scan response. True if its content differs from the
    /// previous one of the same kind.
    fn store_packet(&mut self, r: AdvReport) -> bool {
        if r.adv_type == AdvType::ScanResponse {
            self.scan_response_count += 1;
            let changed = !self
                .scan_response
                .as_ref()
                .is_some_and(|p| same_content(p, &r, false));
            self.scan_response = Some(r);
            return changed;
        }
        if let Some(last) = self.last_primary_ts {
            let dt = r.ts_ms - last;
            if dt > 0.0 && dt <= INTERVAL_MAX_MS {
                self.intervals.push_back(dt);
                if self.intervals.len() > INTERVAL_WINDOW {
                    self.intervals.pop_front();
                }
                let mut buf = [0.0; INTERVAL_WINDOW];
                let n = self.intervals.len();
                for (dst, src) in buf.iter_mut().zip(self.intervals.iter()) {
                    *dst = *src;
                }
                self.interval_ms = Some(median(&buf[..n]));
            }
        }
        self.last_primary_ts = Some(r.ts_ms);
        let changed = !self.adv.as_ref().is_some_and(|p| same_content(p, &r, true));
        self.adv = Some(r);
        changed
    }

    fn remerge(&mut self) {
        let adv = self.adv.as_ref();
        let rsp = self.scan_response.as_ref();
        // Name: complete beats shortened; adv beats scan response; otherwise keep the previous.
        let candidates: Vec<(&str, bool)> = [adv, rsp]
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let name = p.local_name.as_deref().filter(|n| !n.is_empty())?;
                let complete = has_type(&p.sections, ad_type::COMPLETE_NAME)
                    || !has_type(&p.sections, ad_type::SHORTENED_NAME);
                Some((name, complete))
            })
            .collect();
        let best = candidates
            .iter()
            .find(|c| c.1)
            .or_else(|| candidates.first())
            .copied();
        if let Some((name, complete)) = best
            && (complete || !self.name_complete || self.name.is_none())
        {
            self.name = Some(name.to_owned());
            self.name_complete = complete;
        }

        let mut uuids: Vec<String> = Vec::new();
        for u in [adv, rsp]
            .into_iter()
            .flatten()
            .flat_map(|p| &p.service_uuids)
        {
            let k = u.to_ascii_lowercase();
            if !uuids.contains(&k) {
                uuids.push(k);
            }
        }
        self.service_uuids = uuids;

        let mut mfg: Vec<ManufacturerData> = Vec::new();
        for m in [adv, rsp]
            .into_iter()
            .flatten()
            .flat_map(|p| &p.manufacturer_data)
        {
            if !mfg.contains(m) {
                mfg.push(m.clone());
            }
        }
        self.manufacturer_data = mfg;

        let mut sd: Vec<ServiceData> = Vec::new();
        for s in [adv, rsp]
            .into_iter()
            .flatten()
            .flat_map(|p| &p.service_data)
        {
            if !sd.iter().any(|x| x.uuid.eq_ignore_ascii_case(&s.uuid)) {
                sd.push(s.clone());
            }
        }
        self.service_data = sd;

        if let Some(tx) = adv
            .and_then(|a| a.tx_power)
            .or_else(|| rsp.and_then(|r| r.tx_power))
        {
            self.tx_power = Some(tx);
        }
        if let Some(a) = adv {
            self.connectable = a.connectable;
            self.adv_type = a.adv_type;
            self.extended = self.extended || a.adv_type == AdvType::Extended;
        } else if let Some(r) = rsp {
            self.connectable = self.connectable || r.connectable;
        }

        // Beacon frames are sticky per type: Eddystone interleaves UID/URL/EID with TLM frames
        // and both should stay visible. A newer frame of the same type replaces the older one.
        let fresh = find_beacons(&self.manufacturer_data, &self.service_data);
        let mut beacons = fresh.clone();
        beacons.extend(
            self.beacons
                .drain(..)
                .filter(|b| !fresh.iter().any(|f| f.kind() == b.kind())),
        );
        beacons.sort_by_key(Beacon::kind);
        self.beacons = beacons;
        self.ref_power = reference_power(
            beacon_reference_power(&self.beacons),
            self.tx_power.map(f64::from),
            DEFAULT_REF_POWER,
        );
        let m = resolve_manufacturer(
            &self.manufacturer_data,
            &self.service_data,
            &self.service_uuids,
        );
        (self.manufacturer, self.manufacturer_source) = match m {
            Some((label, src)) => (Some(label), Some(src)),
            None => (None, None),
        };
        self.data_rev += 1;
    }

    pub fn kind(&self) -> DeviceKind {
        if !self.beacons.is_empty() {
            DeviceKind::Beacon
        } else if self.connectable {
            DeviceKind::Connectable
        } else {
            DeviceKind::Other
        }
    }

    /// Unique beacon family labels ("iBeacon", "Eddystone-UID", …) in display order.
    pub fn beacon_labels(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for b in &self.beacons {
            let l = b.kind().label();
            if !out.contains(&l) {
                out.push(l);
            }
        }
        out
    }
}

// ───────────────────────────── filters / sorting ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanFilter {
    /// Devices with smoothed RSSI below this are hidden; `None` = no limit.
    pub min_rssi: Option<i32>,
    /// Case-insensitive substring of name, address (separators optional) or manufacturer.
    pub text: String,
    pub named_only: bool,
    pub connectable_only: bool,
}

impl ScanFilter {
    pub fn is_active(&self) -> bool {
        self.min_rssi.is_some()
            || !self.text.trim().is_empty()
            || self.named_only
            || self.connectable_only
    }
}

/// Prepared text matcher (build once per filter change, then test each device).
pub struct TextMatcher {
    q: String,
    q_addr: String,
    addr_like: bool,
}

impl TextMatcher {
    pub fn new(text: &str) -> TextMatcher {
        let q = text.trim().to_lowercase();
        let q_addr: String = q
            .chars()
            .filter(|c| c.is_ascii_digit() || ('a'..='f').contains(c))
            .collect();
        let addr_like = !q.is_empty()
            && q.chars().all(|c| {
                c.is_ascii_digit() || ('a'..='f').contains(&c) || matches!(c, ':' | '-' | ' ')
            });
        TextMatcher {
            q,
            q_addr,
            addr_like,
        }
    }

    pub fn matches(&self, d: &ScanDevice) -> bool {
        let q = self.q.as_str();
        if q.is_empty() {
            return true;
        }
        if d.name
            .as_ref()
            .is_some_and(|n| n.to_lowercase().contains(q))
        {
            return true;
        }
        let addr = d.address.to_ascii_lowercase();
        if addr.contains(q) {
            return true;
        }
        if self.q_addr.len() >= 2 && self.addr_like && addr.replace(':', "").contains(&self.q_addr)
        {
            return true;
        }
        if d.manufacturer
            .as_ref()
            .is_some_and(|m| m.to_lowercase().contains(q))
        {
            return true;
        }
        // "0x004c" / "0xfe2c" finds the company ID or member UUID behind the label.
        q.starts_with("0x")
            && d.manufacturer_source
                .is_some_and(|s| s.hex().to_ascii_lowercase() == q)
    }
}

/// Prepared device filter.
pub struct DeviceFilter<'a> {
    f: &'a ScanFilter,
    text: TextMatcher,
}

impl<'a> DeviceFilter<'a> {
    pub fn new(f: &'a ScanFilter) -> DeviceFilter<'a> {
        DeviceFilter {
            f,
            text: TextMatcher::new(&f.text),
        }
    }

    pub fn matches(&self, d: &ScanDevice) -> bool {
        if let Some(min) = self.f.min_rssi
            && d.rssi_smooth < f64::from(min)
        {
            return false;
        }
        if self.f.named_only && d.name.is_none() {
            return false;
        }
        if self.f.connectable_only && !d.connectable {
            return false;
        }
        self.text.matches(d)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortKey {
    Name,
    Address,
    Rssi,
    Interval,
    Manufacturer,
    Count,
    LastSeen,
    /// No column sorts by it yet; kept for parity with `SortKey` (and a
    /// persisted `"firstSeen"` is still read).
    FirstSeen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortKey {
    /// Direction a column starts with when first clicked (`NATURAL_DIR`).
    pub fn natural_dir(self) -> SortDir {
        match self {
            SortKey::Name
            | SortKey::Address
            | SortKey::Interval
            | SortKey::Manufacturer
            | SortKey::FirstSeen => SortDir::Asc,
            SortKey::Rssi | SortKey::Count | SortKey::LastSeen => SortDir::Desc,
        }
    }
}

/// Case-insensitive natural string order (≈ `localeCompare(.., {sensitivity: "base",
/// numeric: true})`): digit runs compare by value.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.next_if(char::is_ascii_digit) {
                    na.push(c);
                }
                let mut nb = String::new();
                while let Some(c) = bi.next_if(char::is_ascii_digit) {
                    nb.push(c);
                }
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.to_lowercase().cmp(y.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

/// Missing values sort last regardless of direction.
fn nulls_last<T>(a: Option<T>, b: Option<T>, cmp: impl FnOnce(T, T) -> Ordering) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => cmp(x, y),
    }
}

/// Comparator for a key and direction. Missing values sort last; ties fall back to address.
pub fn compare_devices(key: SortKey, dir: SortDir, a: &ScanDevice, b: &ScanDevice) -> Ordering {
    let signed = |o: Ordering| if dir == SortDir::Asc { o } else { o.reverse() };
    let by = match key {
        SortKey::Name => nulls_last(a.name.as_deref(), b.name.as_deref(), |x, y| {
            signed(natural_cmp(x, y))
        }),
        SortKey::Address => signed(natural_cmp(&a.address, &b.address)),
        SortKey::Rssi => signed(a.rssi_smooth.total_cmp(&b.rssi_smooth)),
        SortKey::Interval => {
            nulls_last(a.interval_ms, b.interval_ms, |x, y| signed(x.total_cmp(&y)))
        }
        SortKey::Manufacturer => nulls_last(
            a.manufacturer.as_deref(),
            b.manufacturer.as_deref(),
            |x, y| signed(natural_cmp(x, y)),
        ),
        SortKey::Count => signed(a.adv_count.cmp(&b.adv_count)),
        SortKey::LastSeen => signed(a.last_seen.total_cmp(&b.last_seen)),
        SortKey::FirstSeen => signed(a.first_seen.total_cmp(&b.first_seen)),
    };
    by.then_with(|| natural_cmp(&a.address, &b.address))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::beacon::BeaconType;
    use super::super::distance::RefPowerSource;
    use super::*;

    const ADDR: &str = "AA:BB:CC:DD:EE:01";

    pub(crate) fn adv() -> AdvReport {
        AdvReport {
            address: ADDR.into(),
            address_type: AddressType::Random,
            rssi: -60,
            tx_power: None,
            ts_ms: 1000.0,
            adv_type: AdvType::ConnectableUndirected,
            connectable: true,
            local_name: None,
            service_uuids: vec![],
            manufacturer_data: vec![],
            service_data: vec![],
            sections: vec![sec(0x01, "06")],
        }
    }

    fn sec(ad_type: u8, data: &str) -> AdvSection {
        AdvSection {
            ad_type,
            data: data.into(),
        }
    }

    fn mfg(company_id: u16, data: &str) -> ManufacturerData {
        ManufacturerData {
            company_id,
            data: data.into(),
        }
    }

    fn sd(uuid: &str, data: &str) -> ServiceData {
        ServiceData {
            uuid: uuid.into(),
            data: data.into(),
        }
    }

    fn u(n: u16) -> String {
        format!("0000{n:04x}-0000-1000-8000-00805f9b34fb")
    }

    #[test]
    fn merges_advertisement_and_scan_response() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let mut d = ScanDevice::new(AdvReport {
            service_uuids: vec![u(0x180f)],
            tx_power: Some(4),
            ..adv()
        });
        assert_eq!(d.name, None);
        d.apply(AdvReport {
            adv_type: AdvType::ScanResponse,
            ts_ms: 1005.0,
            rssi: -62,
            local_name: Some("Sensor".into()),
            sections: vec![sec(0x09, "53656E736F72")],
            service_uuids: vec![u(0x180a)],
            manufacturer_data: vec![mfg(0x0059, "01")],
            ..adv()
        });
        assert_eq!(d.name.as_deref(), Some("Sensor"));
        assert!(d.name_complete);
        assert_eq!(d.service_uuids.len(), 2);
        assert_eq!(d.manufacturer.as_deref(), Some("Nordic Semiconductor ASA"));
        assert_eq!(d.tx_power, Some(4));
        assert_eq!(
            d.ref_power,
            RefPower {
                dbm: -37.0,
                source: RefPowerSource::TxPower
            }
        );
        assert_eq!(d.adv_count, 2);
        assert_eq!(d.scan_response_count, 1);
        assert_eq!(d.scan_response.as_ref().map(|r| r.sections.len()), Some(1));
        assert_eq!(d.adv.as_ref().map(|r| r.sections.len()), Some(1));
        // the name is sticky when later packets omit it
        d.apply(AdvReport {
            ts_ms: 1100.0,
            ..adv()
        });
        assert_eq!(d.name.as_deref(), Some("Sensor"));
    }

    #[test]
    fn keeps_complete_name_over_shortened() {
        let mut d = ScanDevice::new(AdvReport {
            local_name: Some("Long Name".into()),
            sections: vec![sec(0x09, "00")],
            ..adv()
        });
        d.apply(AdvReport {
            ts_ms: 1100.0,
            local_name: Some("Long".into()),
            sections: vec![sec(0x08, "00")],
            ..adv()
        });
        assert_eq!(d.name.as_deref(), Some("Long Name"));
    }

    #[test]
    fn interval_from_primary_packets_only() {
        let mut d = ScanDevice::new(AdvReport {
            ts_ms: 0.0,
            ..adv()
        });
        for i in 1..=20u32 {
            d.apply(AdvReport {
                ts_ms: f64::from(i * 100 + i % 3),
                ..adv()
            });
            d.apply(AdvReport {
                ts_ms: f64::from(i * 100 + 2),
                adv_type: AdvType::ScanResponse,
                sections: vec![],
                ..adv()
            });
        }
        let iv = d.interval_ms.expect("interval known");
        assert!(iv > 95.0 && iv < 105.0, "{iv}");
    }

    #[test]
    fn rssi_history_smoothing_last_seen() {
        let mut d = ScanDevice::new(AdvReport {
            ts_ms: 0.0,
            rssi: -70,
            ..adv()
        });
        for i in 1..10u32 {
            d.apply(AdvReport {
                ts_ms: f64::from(i * 100),
                rssi: -50,
                ..adv()
            });
        }
        assert_eq!(d.history.len(), 10);
        assert_eq!(d.rssi, -50);
        assert_eq!(d.rssi_max, -50);
        assert!(d.rssi_smooth < -50.0 && d.rssi_smooth > -70.0);
        assert_eq!(d.last_seen, 900.0);
        assert_eq!(d.first_seen, 0.0);
    }

    #[test]
    fn data_rev_only_on_content_change() {
        let mut d = ScanDevice::new(adv());
        let r0 = d.data_rev;
        d.apply(AdvReport {
            ts_ms: 1100.0,
            rssi: -70,
            ..adv()
        });
        assert_eq!(d.data_rev, r0);
        d.apply(AdvReport {
            ts_ms: 1200.0,
            manufacturer_data: vec![mfg(6, "00")],
            sections: vec![sec(0xff, "060000")],
            ..adv()
        });
        assert_eq!(d.data_rev, r0 + 1);
    }

    #[test]
    fn beacons_use_calibrated_power() {
        let d = ScanDevice::new(AdvReport {
            connectable: false,
            adv_type: AdvType::NonConnectableUndirected,
            manufacturer_data: vec![mfg(
                0x004c,
                "0215E2C56DB5DFFB48D2B060D0F5A71096E0000100FFC3",
            )],
            ..adv()
        });
        assert_eq!(d.kind(), DeviceKind::Beacon);
        assert_eq!(
            d.ref_power,
            RefPower {
                dbm: -61.0,
                source: RefPowerSource::IBeacon
            }
        );
    }

    #[test]
    fn keeps_interleaved_eddystone_frames() {
        let eddy = u(0xfeaa);
        let uid = sd(&eddy, "00EE00112233445566778899AABBCCDDEEFF");
        let tlm = sd(&eddy, "20000BB81780000003E800000E10");
        let mut d = ScanDevice::new(AdvReport {
            connectable: false,
            service_data: vec![uid],
            sections: vec![sec(0x16, "AAFE00")],
            ..adv()
        });
        d.apply(AdvReport {
            ts_ms: 2000.0,
            connectable: false,
            service_data: vec![tlm],
            sections: vec![sec(0x16, "AAFE20")],
            ..adv()
        });
        assert_eq!(
            d.beacons.iter().map(Beacon::kind).collect::<Vec<_>>(),
            [BeaconType::EddystoneUid, BeaconType::EddystoneTlm]
        );
        assert_eq!(
            d.ref_power,
            RefPower {
                dbm: -18.0 - 41.0,
                source: RefPowerSource::Eddystone
            }
        );
    }

    fn dev(address: &str, name: Option<&str>, rssi: i16, connectable: bool) -> ScanDevice {
        ScanDevice::new(AdvReport {
            address: address.into(),
            local_name: name.map(Into::into),
            rssi,
            connectable,
            sections: if name.is_some() {
                vec![sec(0x09, "00")]
            } else {
                vec![]
            },
            ..adv()
        })
    }

    fn list() -> Vec<ScanDevice> {
        vec![
            dev("AA:00:00:00:00:03", Some("Zeta"), -80, true),
            dev("AA:00:00:00:00:01", None, -40, false),
            dev("AA:00:00:00:00:02", Some("alpha"), -60, true),
        ]
    }

    fn filtered<'a>(all: &'a [ScanDevice], f: &ScanFilter) -> Vec<&'a ScanDevice> {
        let m = DeviceFilter::new(f);
        all.iter().filter(|d| m.matches(d)).collect()
    }

    #[test]
    fn filters() {
        let l = list();
        let f = |min_rssi, text: &str, named_only, connectable_only| ScanFilter {
            min_rssi,
            text: text.into(),
            named_only,
            connectable_only,
        };
        assert_eq!(filtered(&l, &f(Some(-70), "", false, false)).len(), 2);
        assert_eq!(filtered(&l, &f(None, "", true, false)).len(), 2);
        assert_eq!(filtered(&l, &f(None, "", false, true)).len(), 2);
        assert_eq!(filtered(&l, &f(None, "ALP", false, false)).len(), 1);
        assert_eq!(
            filtered(&l, &f(None, "0001", false, false))[0].address,
            "AA:00:00:00:00:01"
        );
    }

    fn sorted(mut l: Vec<ScanDevice>, key: SortKey, dir: SortDir) -> Vec<ScanDevice> {
        l.sort_by(|a, b| compare_devices(key, dir, a, b));
        l
    }

    #[test]
    fn sorts_with_nulls_last() {
        let names = |l: Vec<ScanDevice>| l.into_iter().map(|d| d.name).collect::<Vec<_>>();
        assert_eq!(
            names(sorted(list(), SortKey::Name, SortDir::Asc)),
            [Some("alpha".into()), Some("Zeta".into()), None]
        );
        assert_eq!(
            names(sorted(list(), SortKey::Name, SortDir::Desc)),
            [Some("Zeta".into()), Some("alpha".into()), None]
        );
        let rssi: Vec<i16> = sorted(list(), SortKey::Rssi, SortDir::Desc)
            .iter()
            .map(|d| d.rssi)
            .collect();
        assert_eq!(rssi, [-40, -60, -80]);
    }

    const FAST_PAIR: u16 = 0xfe2c; // member UUID → Google LLC
    const TILE: u16 = 0xfeed; // member UUID → Tile, Inc.

    #[test]
    fn manufacturer_from_company_id() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let d = ScanDevice::new(AdvReport {
            manufacturer_data: vec![mfg(0x004c, "1005")],
            service_uuids: vec![u(FAST_PAIR)],
            ..adv()
        });
        assert_eq!(d.manufacturer.as_deref(), Some("Apple, Inc."));
        assert_eq!(
            d.manufacturer_source,
            Some(ManufacturerSource::CompanyId {
                company_id: 0x004c,
                known: true
            })
        );
        assert!(
            !d.manufacturer_source
                .is_some_and(ManufacturerSource::is_inferred)
        );
    }

    #[test]
    fn unknown_company_id_as_hex() {
        let d = ScanDevice::new(AdvReport {
            manufacturer_data: vec![mfg(0xfff0, "00")],
            service_uuids: vec![u(FAST_PAIR)],
            ..adv()
        });
        assert_eq!(d.manufacturer.as_deref(), Some("0xFFF0"));
        assert_eq!(
            d.manufacturer_source,
            Some(ManufacturerSource::CompanyId {
                company_id: 0xfff0,
                known: false
            })
        );
    }

    #[test]
    fn falls_back_to_member_service_uuid_owner() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let d = ScanDevice::new(AdvReport {
            service_uuids: vec![u(0x180f), u(TILE)],
            ..adv()
        });
        assert_eq!(d.manufacturer.as_deref(), Some("Tile, Inc."));
        assert_eq!(
            d.manufacturer_source,
            Some(ManufacturerSource::ServiceUuid { uuid16: 0xfeed })
        );
        assert!(
            d.manufacturer_source
                .is_some_and(ManufacturerSource::is_inferred)
        );
    }

    #[test]
    fn prefers_service_data_uuids() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let d = ScanDevice::new(AdvReport {
            service_uuids: vec![u(TILE)],
            service_data: vec![sd(&u(FAST_PAIR), "00")],
            ..adv()
        });
        assert_eq!(d.manufacturer.as_deref(), Some("Google LLC"));
        assert_eq!(
            d.manufacturer_source,
            Some(ManufacturerSource::ServiceData { uuid16: 0xfe2c })
        );
    }

    #[test]
    fn alias_only_explains_the_source() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let d = ScanDevice::new(AdvReport {
            service_data: vec![sd(&u(0xfeaa), "10")],
            ..adv()
        });
        assert_eq!(d.manufacturer.as_deref(), Some("Google LLC"));
        assert_eq!(
            d.manufacturer_source
                .map(ManufacturerSource::detail)
                .as_deref(),
            Some("0xFEAA (Eddystone)")
        );
        assert_eq!(
            ManufacturerSource::ServiceUuid { uuid16: 0xfeed }.detail(),
            "0xFEED"
        );
        assert_eq!(
            ManufacturerSource::CompanyId {
                company_id: 0x004c,
                known: true
            }
            .detail(),
            "0x004C"
        );
    }

    #[test]
    fn ignores_sig_sdo_128bit_and_unassigned() {
        assert_eq!(
            resolve_manufacturer(
                &[],
                &[sd(&u(0xfffd), "")],
                &[
                    u(0x180d),
                    "6e400001-b5a3-f393-e0a9-e50e24dcca9e".into(),
                    u(0xfc00)
                ]
            ),
            None
        );
        let d = ScanDevice::new(AdvReport {
            service_uuids: vec![u(0x180d)],
            ..adv()
        });
        assert_eq!(d.manufacturer, None);
        assert_eq!(d.manufacturer_source, None);
    }

    #[test]
    fn updates_when_manufacturer_data_arrives_later() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let mut d = ScanDevice::new(AdvReport {
            service_uuids: vec![u(FAST_PAIR)],
            ..adv()
        });
        assert!(
            d.manufacturer_source
                .is_some_and(ManufacturerSource::is_inferred)
        );
        d.apply(AdvReport {
            adv_type: AdvType::ScanResponse,
            ts_ms: 1010.0,
            manufacturer_data: vec![mfg(0x00e0, "00")],
            sections: vec![],
            ..adv()
        });
        assert_eq!(d.manufacturer.as_deref(), Some("Google"));
        assert!(matches!(
            d.manufacturer_source,
            Some(ManufacturerSource::CompanyId { .. })
        ));
    }

    #[test]
    fn search_and_sort_use_fallback_label() {
        // Needs the real SIG tables: skipped with the stubs of the public source release.
        if !crate::names::SIG_TABLES_INCLUDED {
            return;
        }
        let mk = |address: &str, r: AdvReport| {
            ScanDevice::new(AdvReport {
                address: address.into(),
                ..r
            })
        };
        let inferred = mk(
            "AA:00:00:00:00:11",
            AdvReport {
                service_uuids: vec![u(TILE)],
                ..adv()
            },
        );
        let stated = mk(
            "AA:00:00:00:00:12",
            AdvReport {
                manufacturer_data: vec![mfg(0x004c, "00")],
                ..adv()
            },
        );
        let unknown = mk(
            "AA:00:00:00:00:13",
            AdvReport {
                manufacturer_data: vec![mfg(0xfff0, "00")],
                ..adv()
            },
        );
        let none = mk("AA:00:00:00:00:14", adv());
        let all = vec![none, inferred, unknown, stated];
        let f = |text: &str| {
            filtered(
                &all,
                &ScanFilter {
                    text: text.into(),
                    ..ScanFilter::default()
                },
            )
            .iter()
            .map(|d| d.address.clone())
            .collect::<Vec<_>>()
        };
        assert_eq!(f("tile"), ["AA:00:00:00:00:11"]);
        assert_eq!(f("0xFEED"), ["AA:00:00:00:00:11"]);
        assert_eq!(f("0x004c"), ["AA:00:00:00:00:12"]);
        assert_eq!(f("0xfff0"), ["AA:00:00:00:00:13"]);
        let mfgs = |dir| {
            sorted(all.clone(), SortKey::Manufacturer, dir)
                .into_iter()
                .map(|d| d.manufacturer)
                .collect::<Vec<_>>()
        };
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(
            mfgs(SortDir::Asc),
            [s("0xFFF0"), s("Apple, Inc."), s("Tile, Inc."), None]
        );
        assert_eq!(
            mfgs(SortDir::Desc),
            [s("Tile, Inc."), s("Apple, Inc."), s("0xFFF0"), None]
        );
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural_cmp("a2", "a10"), Ordering::Less);
        assert_eq!(natural_cmp("Alpha", "alpha"), Ordering::Equal);
        assert_eq!(natural_cmp("0xFFF0", "Apple"), Ordering::Less);
    }
}
