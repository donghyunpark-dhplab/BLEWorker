//! Adapter choice and `AdapterInfo` from `org.bluez.Adapter1` /
//! `org.bluez.LEAdvertisingManager1` properties (pure; no bus access).
//!
//! Choice (docs/ARCHITECTURE.md §12.1): `BLEWORKER_ADAPTER=hciN` names the adapter (absent → no
//! adapter, never a silent fallback to another one); otherwise the adapter chosen earlier is
//! kept while it exists (so powering it off shows "radio off" instead of switching to another
//! adapter), else the first powered adapter, else the first one, in `hciN` order.

use crate::addr::BtAddr;
use crate::types::{AdapterInfo, BackendKind};

use super::props::{self, PropMap};

/// Environment variable naming the adapter to use (`hci1` or `/org/bluez/hci1`).
pub(crate) const ADAPTER_ENV: &str = "BLEWORKER_ADAPTER";

/// BlueZ object path prefix of adapters.
const BLUEZ_ROOT: &str = "/org/bluez/";

/// `/org/bluez/hci1` → `hci1`.
pub(crate) fn adapter_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Normalize the `BLEWORKER_ADAPTER` value to an object path (`None` if empty).
pub(crate) fn wanted_path(env: Option<&str>) -> Option<String> {
    let v = env?.trim();
    if v.is_empty() {
        return None;
    }
    Some(if v.starts_with('/') {
        v.to_owned()
    } else {
        format!("{BLUEZ_ROOT}{v}")
    })
}

/// Sort key: numeric `hciN` index, then the path.
fn order_key(path: &str) -> (u32, &str) {
    let n = adapter_name(path)
        .strip_prefix("hci")
        .and_then(|d| d.parse().ok())
        .unwrap_or(u32::MAX);
    (n, path)
}

/// One adapter as seen in the object mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate<'a> {
    pub path: &'a str,
    pub powered: bool,
}

/// Choose the adapter (see the module docs). `adapters` may be in any order.
pub(crate) fn pick_adapter(
    adapters: &[Candidate<'_>],
    wanted: Option<&str>,
    current: Option<&str>,
) -> Option<String> {
    if let Some(w) = wanted {
        return adapters
            .iter()
            .find(|a| a.path == w)
            .map(|a| a.path.to_owned());
    }
    if let Some(c) = current
        && adapters.iter().any(|a| a.path == c)
    {
        return Some(c.to_owned());
    }
    let mut sorted: Vec<&Candidate<'_>> = adapters.iter().collect();
    sorted.sort_by(|a, b| order_key(a.path).cmp(&order_key(b.path)));
    sorted
        .iter()
        .find(|a| a.powered)
        .or_else(|| sorted.first())
        .map(|a| a.path.to_owned())
}

/// Roles advertised by `Adapter1.Roles` (BlueZ 5.55+): (central, peripheral). Absent → assume
/// an LE central without peripheral support (we cannot know before 5.55).
pub(crate) fn roles(adapter: &PropMap) -> (bool, bool) {
    match props::get_str_list(adapter, "Roles") {
        Some(r) => (
            r.iter().any(|x| x == "central"),
            r.iter().any(|x| x == "peripheral"),
        ),
        None => (true, false),
    }
}

/// Snapshot of one adapter. `adv_manager` is the same object's `LEAdvertisingManager1`,
/// `gatt_manager` whether it also has a `GattManager1`.
///
/// `peripheral_supported` needs all three: the peripheral role in `Roles`, a GATT manager (our
/// application) and an advertising manager (a controller without advertising has none).
pub(crate) fn adapter_info(
    adapter: &PropMap,
    adv_manager: Option<&PropMap>,
    gatt_manager: bool,
) -> AdapterInfo {
    let (central, role_peripheral) = roles(adapter);
    let peripheral = role_peripheral && gatt_manager && adv_manager.is_some();
    // `SupportedSecondaryChannels` exists only when the controller supports extended
    // advertising (1M secondary PHY is mandatory then).
    let extended = adv_manager
        .and_then(|m| props::get_str_list(m, "SupportedSecondaryChannels"))
        .is_some_and(|c| !c.is_empty());
    let address = props::get_str(adapter, "Address")
        .and_then(|a| BtAddr::parse(a).ok())
        .map(|a| a.to_string());
    let name = props::get_str(adapter, "Alias")
        .or_else(|| props::get_str(adapter, "Name"))
        .map(str::to_owned)
        .filter(|n| !n.is_empty());
    AdapterInfo {
        // A BR/EDR-only controller has no LE central role: no usable adapter for us.
        available: central,
        radio_on: props::get_bool(adapter, "Powered").unwrap_or(false),
        address,
        name,
        central_supported: central,
        peripheral_supported: peripheral,
        extended_advertising_supported: extended,
        backend: BackendKind::Bluez,
        backend_version: bluez_version(adapter),
        passive_scan_supported: BackendKind::Bluez.passive_scan_supported(),
        raw_advertising_supported: BackendKind::Bluez.raw_advertising_supported(),
    }
}

/// BlueZ version from `Adapter1.Modalias` (`usb:v1D6Bp0246d0555`): bluetoothd's default Device
/// ID is vendor 0x1D6B (Linux Foundation), product 0x0246 and version `major << 8 | minor`
/// (BCD-like: `d0555` = 5.85). `None` when absent or when `DeviceID` in `main.conf` replaced
/// the default.
pub(crate) fn bluez_version(adapter: &PropMap) -> Option<String> {
    let m = props::get_str(adapter, "Modalias")?;
    let (_, rest) = m.split_once(':')?;
    let rest = rest.strip_prefix('v')?;
    let (vendor, rest) = rest.split_once('p')?;
    let (product, version) = rest.split_once('d')?;
    if !vendor.eq_ignore_ascii_case("1D6B") || !product.eq_ignore_ascii_case("0246") {
        return None;
    }
    let v = u16::from_str_radix(version, 16).ok()?;
    Some(format!("{}.{}", v >> 8, v & 0xFF))
}

#[cfg(test)]
mod tests {
    use zbus::OwnedVariant;

    use super::super::props::build::*;
    use super::*;

    fn c(path: &str, powered: bool) -> Candidate<'_> {
        Candidate { path, powered }
    }

    #[test]
    fn env_value_to_path() {
        assert_eq!(
            wanted_path(Some("hci1")).as_deref(),
            Some("/org/bluez/hci1")
        );
        assert_eq!(
            wanted_path(Some(" /org/bluez/hci0 ")).as_deref(),
            Some("/org/bluez/hci0")
        );
        assert_eq!(wanted_path(Some("  ")), None);
        assert_eq!(wanted_path(None), None);
        assert_eq!(adapter_name("/org/bluez/hci3"), "hci3");
    }

    #[test]
    fn pick_first_powered_in_index_order() {
        let a = [
            c("/org/bluez/hci10", true),
            c("/org/bluez/hci2", false),
            c("/org/bluez/hci3", true),
        ];
        assert_eq!(
            pick_adapter(&a, None, None).as_deref(),
            Some("/org/bluez/hci3")
        );
        // None powered → first by index.
        let b = [c("/org/bluez/hci1", false), c("/org/bluez/hci0", false)];
        assert_eq!(
            pick_adapter(&b, None, None).as_deref(),
            Some("/org/bluez/hci0")
        );
        assert_eq!(pick_adapter(&[], None, None), None);
    }

    #[test]
    fn pick_keeps_current_and_honours_env() {
        let a = [c("/org/bluez/hci0", false), c("/org/bluez/hci1", true)];
        // Current adapter powered off: kept.
        assert_eq!(
            pick_adapter(&a, None, Some("/org/bluez/hci0")).as_deref(),
            Some("/org/bluez/hci0")
        );
        // Current adapter gone: re-pick.
        assert_eq!(
            pick_adapter(&a, None, Some("/org/bluez/hci7")).as_deref(),
            Some("/org/bluez/hci1")
        );
        // Env wins, even when unpowered; a missing env adapter means none.
        assert_eq!(
            pick_adapter(&a, Some("/org/bluez/hci0"), Some("/org/bluez/hci1")).as_deref(),
            Some("/org/bluez/hci0")
        );
        assert_eq!(pick_adapter(&a, Some("/org/bluez/hci5"), None), None);
    }

    #[test]
    fn info_from_properties() {
        let adapter = props(vec![
            ("Address", s("00:00:5e:00:53:03")),
            ("Name", s("host")),
            ("Alias", s("My PC")),
            ("Powered", OwnedVariant::from(true)),
            ("Roles", strs(&["central", "peripheral"])),
            ("Modalias", s("usb:v1D6Bp0246d0555")),
        ]);
        let mgr = props(vec![("SupportedSecondaryChannels", strs(&["1M", "2M"]))]);
        let i = adapter_info(&adapter, Some(&mgr), true);
        assert_eq!(
            i,
            AdapterInfo {
                available: true,
                radio_on: true,
                address: Some("00:00:5E:00:53:03".into()),
                name: Some("My PC".into()),
                central_supported: true,
                peripheral_supported: true,
                extended_advertising_supported: true,
                backend: BackendKind::Bluez,
                backend_version: Some("5.85".into()),
                passive_scan_supported: false,
                raw_advertising_supported: false,
            }
        );
    }

    #[test]
    fn info_defaults_for_old_bluez_and_legacy_controllers() {
        // No Roles (BlueZ < 5.55), no advertising manager, powered off.
        let adapter = props(vec![
            ("Address", s("00:00:5E:00:53:07")),
            ("Name", s("host")),
            ("Powered", OwnedVariant::from(false)),
        ]);
        let i = adapter_info(&adapter, None, true);
        assert!(i.available && i.central_supported);
        assert!(!i.peripheral_supported);
        assert!(!i.radio_on);
        assert!(!i.extended_advertising_supported);
        assert_eq!(i.name.as_deref(), Some("host"));
        // Manager without secondary channels: legacy advertising only.
        let mgr = props(vec![("SupportedInstances", OwnedVariant::from(4u8))]);
        assert!(!adapter_info(&adapter, Some(&mgr), true).extended_advertising_supported);
        // BR/EDR-only controller.
        let bredr = props(vec![
            ("Roles", strs(&[])),
            ("Powered", OwnedVariant::from(true)),
        ]);
        let i = adapter_info(&bredr, None, false);
        assert!(!i.available && !i.central_supported);
    }

    /// The peripheral role is reported only with the role and both managers.
    #[test]
    fn peripheral_needs_role_and_managers() {
        let adapter = props(vec![
            ("Powered", OwnedVariant::from(true)),
            ("Roles", strs(&["central", "peripheral"])),
        ]);
        let mgr = props(vec![("SupportedInstances", OwnedVariant::from(4u8))]);
        assert!(adapter_info(&adapter, Some(&mgr), true).peripheral_supported);
        assert!(!adapter_info(&adapter, None, true).peripheral_supported);
        assert!(!adapter_info(&adapter, Some(&mgr), false).peripheral_supported);
        let central_only = props(vec![
            ("Powered", OwnedVariant::from(true)),
            ("Roles", strs(&["central"])),
        ]);
        assert!(!adapter_info(&central_only, Some(&mgr), true).peripheral_supported);
    }
}
