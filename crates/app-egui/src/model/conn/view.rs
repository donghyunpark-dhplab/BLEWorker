//! Presentation helpers for the Connections tab, plus
//! the small address / text helpers the tab uses (address normalization, HEX to text and
//! ASCII).

use ble_core::types::{CharProperty, GattCharacteristic, GattService};

use crate::names::uuid16;

/// Display order of characteristic properties (`PROPERTY_ORDER`).
pub const PROPERTY_ORDER: [CharProperty; 8] = [
    CharProperty::Read,
    CharProperty::Write,
    CharProperty::WriteWithoutResponse,
    CharProperty::Notify,
    CharProperty::Indicate,
    CharProperty::Broadcast,
    CharProperty::AuthenticatedSignedWrites,
    CharProperty::ExtendedProperties,
];

pub fn sorted_properties(props: &[CharProperty]) -> impl Iterator<Item = CharProperty> + '_ {
    PROPERTY_ORDER.into_iter().filter(|p| props.contains(p))
}

/// Contract id of a property (`gatt.props.{id}` / `gatt.propsShort.{id}`).
pub fn prop_id(p: CharProperty) -> &'static str {
    match p {
        CharProperty::Broadcast => "broadcast",
        CharProperty::Read => "read",
        CharProperty::WriteWithoutResponse => "writeWithoutResponse",
        CharProperty::Write => "write",
        CharProperty::Notify => "notify",
        CharProperty::Indicate => "indicate",
        CharProperty::AuthenticatedSignedWrites => "authenticatedSignedWrites",
        CharProperty::ExtendedProperties => "extendedProperties",
    }
}

pub fn prop_key(p: CharProperty) -> String {
    format!("gatt.props.{}", prop_id(p))
}

pub fn prop_short_key(p: CharProperty) -> String {
    format!("gatt.propsShort.{}", prop_id(p))
}

pub fn has(c: &GattCharacteristic, p: CharProperty) -> bool {
    c.properties.contains(&p)
}

pub fn can_read(c: &GattCharacteristic) -> bool {
    has(c, CharProperty::Read)
}

pub fn can_write(c: &GattCharacteristic) -> bool {
    has(c, CharProperty::Write) || has(c, CharProperty::WriteWithoutResponse)
}

pub fn can_subscribe(c: &GattCharacteristic) -> bool {
    has(c, CharProperty::Notify) || has(c, CharProperty::Indicate)
}

/// The characteristic with (declaration) handle `handle` and its service.
pub fn find_char(
    services: Option<&[GattService]>,
    handle: u16,
) -> Option<(&GattService, &GattCharacteristic)> {
    services?.iter().find_map(|s| {
        s.characteristics
            .iter()
            .find(|c| c.handle == handle)
            .map(|c| (s, c))
    })
}

/// Handle of the characteristic owning descriptor `desc_handle`.
pub fn char_of_descriptor(services: Option<&[GattService]>, desc_handle: u16) -> Option<u16> {
    services?
        .iter()
        .flat_map(|s| &s.characteristics)
        .find(|c| c.descriptors.iter().any(|d| d.handle == desc_handle))
        .map(|c| c.handle)
}

/// Is `desc_handle` a Client Characteristic Configuration descriptor (0x2902)?
pub fn is_cccd(services: Option<&[GattService]>, desc_handle: u16) -> bool {
    services
        .into_iter()
        .flatten()
        .flat_map(|s| &s.characteristics)
        .flat_map(|c| &c.descriptors)
        .find(|d| d.handle == desc_handle)
        .is_some_and(|d| uuid16(&d.uuid) == Some(0x2902))
}

pub fn count_chars(services: Option<&[GattService]>) -> usize {
    services.map_or(0, |s| s.iter().map(|s| s.characteristics.len()).sum())
}

/// Human interpretation of a well-known descriptor value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescriptorMeaning {
    Cccd { notify: bool, indicate: bool },
    Text(String),
}

pub fn describe_descriptor(uuid: &str, value: &str) -> Option<DescriptorMeaning> {
    let bytes = ble_core::hex::decode(value).ok()?;
    match uuid16(uuid) {
        Some(0x2902) => bytes.first().map(|&lo| DescriptorMeaning::Cccd {
            notify: lo & 1 != 0,
            indicate: lo & 2 != 0,
        }),
        Some(0x2901) => Some(DescriptorMeaning::Text(bytes_to_text(&bytes))),
        _ => None,
    }
}

/// UTF-8 decode like `TextDecoder` (invalid sequences → U+FFFD, a leading BOM is dropped).
pub fn bytes_to_text(bytes: &[u8]) -> String {
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(b).into_owned()
}

/// Printable ASCII, other bytes as `.`. Invalid HEX → empty.
pub fn hex_to_ascii(hex: &str) -> String {
    ble_core::hex::decode(hex)
        .map(|b| ble_core::hex::to_ascii_preview(&b))
        .unwrap_or_default()
}

/// The value as UTF-8 text if it is (mostly, ≥ 90 %) printable, else `None`.
pub fn printable_text(hex: &str) -> Option<String> {
    let bytes = ble_core::hex::decode(hex).ok()?;
    let text = bytes_to_text(&bytes);
    if text.is_empty() {
        return None;
    }
    let total = text.chars().count();
    let printable = text
        .chars()
        .filter(|&ch| {
            let c = ch as u32;
            (c >= 0x20 && c != 0x7f && c != 0xfffd) || matches!(ch, '\n' | '\r' | '\t')
        })
        .count();
    (printable as f64 / total as f64 >= 0.9).then_some(text)
}

/// Normalizes user input to the contract address form ("AA:BB:CC:DD:EE:FF"), or `None` if it is
/// not 6 bytes. Accepts `:` / `-` / `.` / whitespace separators or none.
pub fn normalize_address_input(input: &str) -> Option<String> {
    let s: String = input
        .trim()
        .chars()
        .filter(|c| !(c.is_whitespace() || matches!(c, ':' | '.' | '-')))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if s.len() != 12 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(
        s.as_bytes()
            .chunks(2)
            .map(|p| std::str::from_utf8(p).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(":"),
    )
}

/// Short label for tabs: the last two bytes ("EE:FF").
pub fn address_tail(address: &str) -> &str {
    let n = address.len();
    address.get(n.saturating_sub(5)..).unwrap_or(address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ble_core::types::GattDescriptor;

    const CCCD: &str = "00002902-0000-1000-8000-00805f9b34fb";
    const USER_DESC: &str = "00002901-0000-1000-8000-00805f9b34fb";

    fn chr(handle: u16, props: Vec<CharProperty>, descs: &[(u16, &str)]) -> GattCharacteristic {
        GattCharacteristic {
            uuid: "00002a19-0000-1000-8000-00805f9b34fb".into(),
            handle,
            properties: props,
            descriptors: descs
                .iter()
                .map(|&(handle, uuid)| GattDescriptor {
                    uuid: uuid.into(),
                    handle,
                })
                .collect(),
            user_description: None,
        }
    }

    #[test]
    fn properties_sort_and_capabilities() {
        use CharProperty::*;
        let c = chr(3, vec![Notify, WriteWithoutResponse, Read], &[]);
        assert_eq!(
            sorted_properties(&c.properties).collect::<Vec<_>>(),
            [Read, WriteWithoutResponse, Notify]
        );
        assert!(can_read(&c) && can_write(&c) && can_subscribe(&c));
        let w = chr(5, vec![Write], &[]);
        assert!(!can_read(&w) && can_write(&w) && !can_subscribe(&w));
        assert_eq!(
            prop_key(WriteWithoutResponse),
            "gatt.props.writeWithoutResponse"
        );
        assert_eq!(prop_short_key(Indicate), "gatt.propsShort.indicate");
    }

    #[test]
    fn finds_characteristics_and_descriptors() {
        let services = vec![GattService {
            uuid: "0000180f-0000-1000-8000-00805f9b34fb".into(),
            handle: 1,
            characteristics: vec![
                chr(3, vec![], &[(4, CCCD), (5, USER_DESC)]),
                chr(7, vec![], &[]),
            ],
        }];
        let s = Some(services.as_slice());
        assert_eq!(
            find_char(s, 7).map(|(sv, c)| (sv.handle, c.handle)),
            Some((1, 7))
        );
        assert!(
            find_char(s, 4).is_none(),
            "descriptor handles are not characteristics"
        );
        assert_eq!(char_of_descriptor(s, 5), Some(3));
        assert_eq!(char_of_descriptor(s, 9), None);
        assert!(is_cccd(s, 4));
        assert!(!is_cccd(s, 5));
        assert!(!is_cccd(None, 4));
        assert_eq!(count_chars(s), 2);
        assert_eq!(count_chars(None), 0);
    }

    #[test]
    fn describes_descriptors() {
        assert_eq!(
            describe_descriptor(CCCD, "0200"),
            Some(DescriptorMeaning::Cccd {
                notify: false,
                indicate: true
            })
        );
        assert_eq!(
            describe_descriptor(USER_DESC, "48692E"),
            Some(DescriptorMeaning::Text("Hi.".into()))
        );
        assert_eq!(describe_descriptor(CCCD, ""), None);
        assert_eq!(describe_descriptor(CCCD, "zz"), None);
        assert_eq!(
            describe_descriptor("00002904-0000-1000-8000-00805f9b34fb", "01"),
            None
        );
    }

    #[test]
    fn printable_text_needs_mostly_printable_utf8() {
        assert_eq!(
            printable_text("48656C6C6F0D0A").as_deref(),
            Some("Hello\r\n")
        );
        assert_eq!(printable_text("EAB080").as_deref(), Some("가"));
        assert_eq!(printable_text("00010203"), None);
        assert_eq!(printable_text(""), None);
        assert_eq!(hex_to_ascii("48690A"), "Hi.");
        assert_eq!(bytes_to_text(&[0xEF, 0xBB, 0xBF, 0x41]), "A");
    }

    /// Address input is normalized to the canonical form.
    #[test]
    fn normalizes_address_input() {
        let n = normalize_address_input;
        assert_eq!(n("aa:bb:cc:dd:ee:ff").as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(n(" AABBCCDDEEFF ").as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(n("aa-bb-cc-dd-ee-ff").as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        for bad in [
            "",
            "AA:BB:CC:DD:EE",
            "GG:BB:CC:DD:EE:FF",
            "AA:BB:CC:DD:EE:FF:00",
        ] {
            assert_eq!(n(bad), None, "{bad}");
        }
        assert_eq!(address_tail("AA:BB:CC:DD:EE:FF"), "EE:FF");
    }
}
