//! Discovery cache keyed by attribute handle (pure; generic over the OS objects so it can be
//! tested without WinRT) + characteristic property bit mappings.

use std::collections::HashMap;

use crate::error::{CoreError, CoreResult};
use crate::types::{CharProperty, PeripheralCharProperty};

/// One cached characteristic.
#[derive(Debug, Clone)]
pub(crate) struct CharSlot<C> {
    pub service_uuid: String,
    pub char_uuid: String,
    /// `GattCharacteristicProperties` bits.
    pub properties: u32,
    pub obj: C,
}

/// One cached descriptor.
#[derive(Debug, Clone)]
pub(crate) struct DescSlot<D> {
    /// Handle of the owning characteristic.
    pub char_handle: u16,
    pub desc_uuid: String,
    pub obj: D,
}

/// handle → characteristic / descriptor for one connection.
#[derive(Debug, Clone)]
pub(crate) struct HandleMap<C, D> {
    chars: HashMap<u16, CharSlot<C>>,
    descs: HashMap<u16, DescSlot<D>>,
}

impl<C, D> Default for HandleMap<C, D> {
    fn default() -> Self {
        Self {
            chars: HashMap::new(),
            descs: HashMap::new(),
        }
    }
}

impl<C, D> HandleMap<C, D> {
    /// Insert; a duplicate handle (should not happen on a sane server) keeps the first.
    pub(crate) fn insert_char(&mut self, handle: u16, slot: CharSlot<C>) -> bool {
        if self.chars.contains_key(&handle) {
            return false;
        }
        self.chars.insert(handle, slot);
        true
    }

    pub(crate) fn insert_desc(&mut self, handle: u16, slot: DescSlot<D>) -> bool {
        if self.descs.contains_key(&handle) {
            return false;
        }
        self.descs.insert(handle, slot);
        true
    }

    pub(crate) fn char_count(&self) -> usize {
        self.chars.len()
    }

    /// Characteristic by handle; unknown → `notFound`.
    pub(crate) fn char(&self, handle: u16) -> CoreResult<&CharSlot<C>> {
        self.chars.get(&handle).ok_or_else(|| {
            CoreError::not_found(format!(
                "no characteristic with handle 0x{handle:04X} (run discovery first)"
            ))
        })
    }

    /// Descriptor by handle, checked against its owning characteristic; → `notFound`.
    pub(crate) fn desc(
        &self,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<(&CharSlot<C>, &DescSlot<D>)> {
        let ch = self.char(char_handle)?;
        match self.descs.get(&desc_handle) {
            Some(d) if d.char_handle == char_handle => Ok((ch, d)),
            Some(d) => Err(CoreError::not_found(format!(
                "descriptor 0x{desc_handle:04X} belongs to characteristic 0x{:04X}, not 0x{char_handle:04X}",
                d.char_handle
            ))),
            None => Err(CoreError::not_found(format!(
                "no descriptor with handle 0x{desc_handle:04X} (run discovery first)"
            ))),
        }
    }
}

// `GattCharacteristicProperties` bits.
pub(crate) const PROP_BROADCAST: u32 = 0x01;
pub(crate) const PROP_READ: u32 = 0x02;
pub(crate) const PROP_WRITE_NO_RSP: u32 = 0x04;
pub(crate) const PROP_WRITE: u32 = 0x08;
pub(crate) const PROP_NOTIFY: u32 = 0x10;
pub(crate) const PROP_INDICATE: u32 = 0x20;
pub(crate) const PROP_SIGNED_WRITE: u32 = 0x40;
pub(crate) const PROP_EXTENDED: u32 = 0x80;

/// Property bits → contract list (spec order).
pub(crate) fn char_properties(bits: u32) -> Vec<CharProperty> {
    const MAP: [(u32, CharProperty); 8] = [
        (PROP_BROADCAST, CharProperty::Broadcast),
        (PROP_READ, CharProperty::Read),
        (PROP_WRITE_NO_RSP, CharProperty::WriteWithoutResponse),
        (PROP_WRITE, CharProperty::Write),
        (PROP_NOTIFY, CharProperty::Notify),
        (PROP_INDICATE, CharProperty::Indicate),
        (PROP_SIGNED_WRITE, CharProperty::AuthenticatedSignedWrites),
        (PROP_EXTENDED, CharProperty::ExtendedProperties),
    ];
    MAP.iter()
        .filter(|(b, _)| bits & b != 0)
        .map(|(_, p)| *p)
        .collect()
}

/// Peripheral profile properties → bits for `GattLocalCharacteristicParameters`.
pub(crate) fn peripheral_property_bits(props: &[PeripheralCharProperty]) -> u32 {
    props.iter().fold(0, |acc, p| {
        acc | match p {
            PeripheralCharProperty::Read => PROP_READ,
            PeripheralCharProperty::Write => PROP_WRITE,
            PeripheralCharProperty::WriteWithoutResponse => PROP_WRITE_NO_RSP,
            PeripheralCharProperty::Notify => PROP_NOTIFY,
            PeripheralCharProperty::Indicate => PROP_INDICATE,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ErrorCode;

    fn slot(c: &str) -> CharSlot<&'static str> {
        CharSlot {
            service_uuid: "s".into(),
            char_uuid: c.into(),
            properties: PROP_READ,
            obj: "obj",
        }
    }

    #[test]
    fn lookups_by_handle() {
        let mut m: HandleMap<&str, &str> = HandleMap::default();
        assert!(m.insert_char(3, slot("a")));
        assert!(!m.insert_char(3, slot("dup")));
        assert!(m.insert_char(7, slot("b")));
        assert!(m.insert_desc(
            4,
            DescSlot {
                char_handle: 3,
                desc_uuid: "2902".into(),
                obj: "d"
            }
        ));
        assert_eq!(m.char_count(), 2);
        assert_eq!(m.char(3).unwrap().char_uuid, "a");
        assert_eq!(m.char(9).unwrap_err().code, ErrorCode::NotFound);
        let (c, d) = m.desc(3, 4).unwrap();
        assert_eq!((c.char_uuid.as_str(), d.desc_uuid.as_str()), ("a", "2902"));
        // Wrong owner / unknown descriptor / unknown char.
        assert_eq!(m.desc(7, 4).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(m.desc(3, 5).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(m.desc(1, 4).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn property_bits() {
        assert_eq!(
            char_properties(0x02 | 0x10 | 0x40 | 0x80 | 0x100),
            vec![
                CharProperty::Read,
                CharProperty::Notify,
                CharProperty::AuthenticatedSignedWrites,
                CharProperty::ExtendedProperties
            ]
        );
        assert!(char_properties(0).is_empty());
        assert_eq!(
            peripheral_property_bits(&[
                PeripheralCharProperty::Read,
                PeripheralCharProperty::WriteWithoutResponse,
                PeripheralCharProperty::Indicate,
            ]),
            PROP_READ | PROP_WRITE_NO_RSP | PROP_INDICATE
        );
        assert_eq!(peripheral_property_bits(&[]), 0);
    }
}
