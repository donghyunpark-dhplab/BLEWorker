//! Virtual GATT database per address. Seeded from the
//! address only, so reconnecting (or another backend seed) shows the same handles:
//! - Generic Access (Device Name, Appearance), Generic Attribute (Service Changed, indicate)
//! - Device Information (manufacturer / model / serial / firmware / hardware strings)
//! - Battery Service (Battery Level: read + notify, CCCD, Presentation Format)
//! - Heart Rate (most devices): Measurement (notify, 1 Hz), Body Sensor Location, Control Point
//! - Custom "UART-like" service:
//!   RX (write / write without response) – echoes to TX; `AA01` = stream 100 Hz,
//!   `AA02` = stream 1000 Hz, `AA00` = stop;
//!   TX (notify);
//!   Environment (read / notify / indicate) – i16 temp ×0.01 °C, u16 humidity ×0.01 %,
//!   u32 counter (LE);
//!   Secure config (read / write) – ATT 0x05 Insufficient Authentication until paired.
//!
//! Pairing: some devices need a PIN ([`SIM_PIN`]), some show a numeric comparison, the rest
//! are Just Works.

use crate::addr::BtAddr;
use crate::error::{CoreError, CoreResult};
use crate::types::{CharProperty, GattCharacteristic, GattDescriptor, GattService};
use crate::uuid;

use super::rng::{Rng, fnv1a};

pub(crate) const PROP_READ: u32 = 0x02;
pub(crate) const PROP_WRITE_NO_RSP: u32 = 0x04;
pub(crate) const PROP_WRITE: u32 = 0x08;
pub(crate) const PROP_NOTIFY: u32 = 0x10;
pub(crate) const PROP_INDICATE: u32 = 0x20;

pub(crate) const UUID_CCCD: u16 = 0x2902;
pub(crate) const UUID_USER_DESCRIPTION: u16 = 0x2901;
pub(crate) const UUID_PRESENTATION: u16 = 0x2904;

/// PIN of devices that use ProvidePin pairing.
pub(crate) const SIM_PIN: &str = "123456";

/// ATT MTU before the exchange.
pub(crate) const DEFAULT_MTU: u16 = 23;

fn props_list(bits: u32) -> Vec<CharProperty> {
    const MAP: [(u32, CharProperty); 5] = [
        (PROP_READ, CharProperty::Read),
        (PROP_WRITE_NO_RSP, CharProperty::WriteWithoutResponse),
        (PROP_WRITE, CharProperty::Write),
        (PROP_NOTIFY, CharProperty::Notify),
        (PROP_INDICATE, CharProperty::Indicate),
    ];
    MAP.iter()
        .filter(|(b, _)| bits & b != 0)
        .map(|(_, p)| *p)
        .collect()
}

fn sig(n: u16) -> String {
    uuid::format(uuid::from_u16(n))
}

fn custom(n: u16) -> String {
    uuid::format(0x7e2a_0000_5c3b_4f7e_9b1a_0d4c_3e2f_1a00 | (u128::from(n) << 96))
}

/// Same wording as `win/util.rs::att_error_name` for the codes the simulator produces.
fn att_name(code: u8) -> &'static str {
    match code {
        0x02 => "Read Not Permitted",
        0x03 => "Write Not Permitted",
        0x05 => "Insufficient Authentication",
        0x0D => "Invalid Attribute Value Length",
        0x0E => "Unlikely Error",
        0x80..=0x9F => "Application Error",
        0xFD => "CCCD Improperly Configured",
        _ => "Reserved",
    }
}

/// A GATT `ProtocolError`, worded like `win/util.rs::gatt_status`.
pub(crate) fn att_error(what: &str, code: u8) -> CoreError {
    CoreError::gatt(
        format!("{what}: ATT error 0x{code:02X} ({})", att_name(code)),
        Some(code),
    )
}

/// Unknown characteristic handle (or no discovery yet), worded like `win/gatt_map.rs`.
pub(crate) fn no_char_error(handle: u16) -> CoreError {
    CoreError::not_found(format!(
        "no characteristic with handle 0x{handle:04X} (run discovery first)"
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CharKind {
    Static,
    Battery,
    HrMeasurement,
    HrControlPoint,
    ServiceChanged,
    UartRx,
    UartTx,
    Environment,
    Secure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PairingKind {
    ConfirmOnly,
    NumericComparison,
    ProvidePin,
}

#[derive(Debug, Clone)]
pub(crate) struct SimDesc {
    pub uuid: String,
    pub short: u16,
    pub handle: u16,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct SimChar {
    pub uuid: String,
    pub service_uuid: String,
    pub handle: u16,
    pub props: u32,
    pub user_description: Option<String>,
    pub descs: Vec<SimDesc>,
    pub kind: CharKind,
    pub value: Vec<u8>,
}

impl SimChar {
    /// Device-side CCCD value (0 = off, 1 = notify, 2 = indicate).
    pub(crate) fn cccd(&self) -> u16 {
        self.descs
            .iter()
            .find(|d| d.short == UUID_CCCD)
            .and_then(|d| d.value.get(..2))
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub(crate) fn set_cccd(&mut self, v: u16) {
        if let Some(d) = self.descs.iter_mut().find(|d| d.short == UUID_CCCD) {
            d.value = v.to_le_bytes().to_vec();
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SimService {
    pub uuid: String,
    pub handle: u16,
    pub chars: Vec<SimChar>,
}

#[derive(Debug, Clone)]
pub(crate) struct Profile {
    pub name: String,
    pub pairing: PairingKind,
    /// MTU after the exchange that follows the connection.
    pub mtu: u16,
    pub services: Vec<SimService>,
}

struct CharSpec {
    uuid: String,
    props: u32,
    kind: CharKind,
    value: Vec<u8>,
    user_description: Option<&'static str>,
    presentation: Option<[u8; 7]>,
}

fn spec(uuid: String, props: u32, value: Vec<u8>) -> CharSpec {
    CharSpec {
        uuid,
        props,
        kind: CharKind::Static,
        value,
        user_description: None,
        presentation: None,
    }
}

const NAME_STEMS: [&str; 8] = [
    "Sim HRM",
    "Sim Sensor",
    "Sim UART",
    "Thermo Tag",
    "Fit Band",
    "Dev Kit",
    "Beacon Pro",
    "Smart Plug",
];

impl Profile {
    /// Deterministic profile of `addr`; `adv_name` (the advertised name) becomes the Device
    /// Name when given.
    pub(crate) fn build(addr: BtAddr, adv_name: Option<String>) -> Self {
        let text = addr.to_string();
        let mut r = Rng::new(fnv1a(&text));
        let suffix: String = text[text.len() - 5..]
            .chars()
            .filter(|c| *c != ':')
            .collect();
        let stem = NAME_STEMS[r.below(NAME_STEMS.len() as u64) as usize];
        let name = adv_name.unwrap_or_else(|| format!("{stem} {suffix}"));
        let pairing = if r.chance(0.35) {
            PairingKind::ProvidePin
        } else if r.chance(0.4) {
            PairingKind::NumericComparison
        } else {
            PairingKind::ConfirmOnly
        };
        let mtu = [247, 247, 185, 517, 23][r.below(5) as usize];
        let has_hr = r.chance(0.65);
        let serial = format!("{:06X}", r.below(0xFF_FFFF));
        let fw = format!("{}.{}.{}", 1 + r.below(3), r.below(10), r.below(20));
        let battery = 40 + r.below(60) as u8;

        let mut specs: Vec<(String, Vec<CharSpec>)> = vec![
            (
                sig(0x1800),
                vec![
                    spec(sig(0x2a00), PROP_READ, name.as_bytes().to_vec()),
                    spec(
                        sig(0x2a01),
                        PROP_READ,
                        (if has_hr { 0x0341u16 } else { 0x0300 })
                            .to_le_bytes()
                            .to_vec(),
                    ),
                ],
            ),
            (
                sig(0x1801),
                vec![CharSpec {
                    kind: CharKind::ServiceChanged,
                    ..spec(sig(0x2a05), PROP_INDICATE, vec![0x01, 0x00, 0xff, 0xff])
                }],
            ),
            (
                sig(0x180a),
                vec![
                    spec(sig(0x2a29), PROP_READ, b"Sim Devices Ltd.".to_vec()),
                    spec(sig(0x2a24), PROP_READ, format!("SIM-{suffix}").into_bytes()),
                    spec(sig(0x2a25), PROP_READ, serial.into_bytes()),
                    spec(sig(0x2a26), PROP_READ, fw.into_bytes()),
                    spec(sig(0x2a27), PROP_READ, b"rev B".to_vec()),
                ],
            ),
            (
                sig(0x180f),
                vec![CharSpec {
                    kind: CharKind::Battery,
                    // uint8, exponent 0, unit percentage (0x27AD), namespace SIG, description 0
                    presentation: Some([0x04, 0x00, 0xad, 0x27, 0x01, 0x00, 0x00]),
                    ..spec(sig(0x2a19), PROP_READ | PROP_NOTIFY, vec![battery])
                }],
            ),
        ];
        if has_hr {
            specs.push((
                sig(0x180d),
                vec![
                    CharSpec {
                        kind: CharKind::HrMeasurement,
                        ..spec(sig(0x2a37), PROP_NOTIFY, vec![0x00, 72])
                    },
                    spec(sig(0x2a38), PROP_READ, vec![0x01]),
                    CharSpec {
                        kind: CharKind::HrControlPoint,
                        ..spec(sig(0x2a39), PROP_WRITE, vec![])
                    },
                ],
            ));
        }
        specs.push((
            custom(0x0001),
            vec![
                CharSpec {
                    kind: CharKind::UartRx,
                    user_description: Some("UART RX (AA01/AA02 = stream, AA00 = stop)"),
                    ..spec(custom(0x0002), PROP_WRITE | PROP_WRITE_NO_RSP, vec![])
                },
                CharSpec {
                    kind: CharKind::UartTx,
                    user_description: Some("UART TX"),
                    ..spec(custom(0x0003), PROP_NOTIFY, vec![])
                },
                CharSpec {
                    kind: CharKind::Environment,
                    user_description: Some("Environment"),
                    ..spec(
                        custom(0x0004),
                        PROP_READ | PROP_NOTIFY | PROP_INDICATE,
                        vec![],
                    )
                },
                CharSpec {
                    kind: CharKind::Secure,
                    user_description: Some("Secure config (pairing required)"),
                    ..spec(
                        custom(0x0005),
                        PROP_READ | PROP_WRITE,
                        vec![0x01, 0x00, 0x3c, 0x00],
                    )
                },
            ],
        ));

        // Handles like a real server: service declaration, then per characteristic its
        // declaration, value and descriptors.
        let mut h: u16 = 1;
        let mut next = || {
            let v = h;
            h += 1;
            v
        };
        let services = specs
            .into_iter()
            .map(|(suuid, chars)| {
                let handle = next();
                let chars = chars
                    .into_iter()
                    .map(|c| {
                        let char_handle = next(); // declaration: the contract's characteristic key
                        next(); // value (descriptors follow it)
                        let mut descs = Vec::new();
                        let mut desc = |short: u16, value: Vec<u8>| {
                            descs.push(SimDesc {
                                uuid: sig(short),
                                short,
                                handle: next(),
                                value,
                            })
                        };
                        if c.props & (PROP_NOTIFY | PROP_INDICATE) != 0 {
                            desc(UUID_CCCD, vec![0, 0]);
                        }
                        if let Some(u) = c.user_description {
                            desc(UUID_USER_DESCRIPTION, u.as_bytes().to_vec());
                        }
                        if let Some(p) = c.presentation {
                            desc(UUID_PRESENTATION, p.to_vec());
                        }
                        SimChar {
                            uuid: c.uuid,
                            service_uuid: suuid.clone(),
                            handle: char_handle,
                            props: c.props,
                            user_description: c.user_description.map(str::to_owned),
                            descs,
                            kind: c.kind,
                            value: c.value,
                        }
                    })
                    .collect();
                SimService {
                    uuid: suuid,
                    handle,
                    chars,
                }
            })
            .collect();
        Self {
            name,
            pairing,
            mtu,
            services,
        }
    }

    pub(crate) fn chars(&self) -> impl Iterator<Item = &SimChar> {
        self.services.iter().flat_map(|s| s.chars.iter())
    }

    pub(crate) fn chars_mut(&mut self) -> impl Iterator<Item = &mut SimChar> {
        self.services.iter_mut().flat_map(|s| s.chars.iter_mut())
    }

    pub(crate) fn char_count(&self) -> usize {
        self.chars().count()
    }

    pub(crate) fn char_by_handle(&self, handle: u16) -> Option<&SimChar> {
        self.chars().find(|c| c.handle == handle)
    }

    pub(crate) fn char_mut(&mut self, handle: u16) -> Option<&mut SimChar> {
        self.chars_mut().find(|c| c.handle == handle)
    }

    pub(crate) fn handle_of(&self, kind: CharKind) -> Option<u16> {
        self.chars().find(|c| c.kind == kind).map(|c| c.handle)
    }

    /// Characteristic by handle; unknown → `notFound` (same wording as `win/gatt_map.rs`).
    pub(crate) fn char(&self, handle: u16) -> CoreResult<&SimChar> {
        self.char_by_handle(handle)
            .ok_or_else(|| no_char_error(handle))
    }

    /// Descriptor by handle, checked against its owning characteristic → `notFound`.
    pub(crate) fn desc(
        &self,
        char_handle: u16,
        desc_handle: u16,
    ) -> CoreResult<(&SimChar, &SimDesc)> {
        let ch = self.char(char_handle)?;
        if let Some(d) = ch.descs.iter().find(|d| d.handle == desc_handle) {
            return Ok((ch, d));
        }
        match self
            .chars()
            .find(|c| c.descs.iter().any(|d| d.handle == desc_handle))
        {
            Some(owner) => Err(CoreError::not_found(format!(
                "descriptor 0x{desc_handle:04X} belongs to characteristic 0x{:04X}, not 0x{char_handle:04X}",
                owner.handle
            ))),
            None => Err(CoreError::not_found(format!(
                "no descriptor with handle 0x{desc_handle:04X} (run discovery first)"
            ))),
        }
    }

    pub(crate) fn to_services(&self) -> Vec<GattService> {
        self.services
            .iter()
            .map(|s| GattService {
                uuid: s.uuid.clone(),
                handle: s.handle,
                characteristics: s
                    .chars
                    .iter()
                    .map(|c| GattCharacteristic {
                        uuid: c.uuid.clone(),
                        handle: c.handle,
                        properties: props_list(c.props),
                        descriptors: c
                            .descs
                            .iter()
                            .map(|d| GattDescriptor {
                                uuid: d.uuid.clone(),
                                handle: d.handle,
                            })
                            .collect(),
                        user_description: c.user_description.clone(),
                    })
                    .collect(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_is_deterministic_and_well_formed() {
        let a = BtAddr::parse("00:00:5E:00:53:01").unwrap();
        let p = Profile::build(a, Some("NUS Dev Board".into()));
        let q = Profile::build(a, Some("NUS Dev Board".into()));
        assert_eq!(p.to_services(), q.to_services());
        assert_eq!(p.name, "NUS Dev Board");
        assert_eq!(
            p.char_by_handle(2).map(|c| c.value.clone()),
            Some(b"NUS Dev Board".to_vec())
        );
        // Handles strictly increasing and unique.
        let mut all = Vec::new();
        for s in &p.services {
            all.push(s.handle);
            for c in &s.chars {
                all.push(c.handle);
                all.extend(c.descs.iter().map(|d| d.handle));
            }
        }
        assert!(all.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(custom(3), "7e2a0003-5c3b-4f7e-9b1a-0d4c3e2f1a00");
        let env = p.handle_of(CharKind::Environment).unwrap();
        let ch = p.char(env).unwrap();
        assert_eq!(ch.descs[0].short, UUID_CCCD);
        assert_eq!(ch.cccd(), 0);
        assert_eq!(ch.user_description.as_deref(), Some("Environment"));
        let cccd = ch.descs[0].handle;
        assert!(p.desc(env, cccd).is_ok());
        assert_eq!(
            p.desc(2, cccd).unwrap_err().code,
            crate::types::ErrorCode::NotFound
        );
        assert_eq!(
            p.char(0xFFFF).unwrap_err().code,
            crate::types::ErrorCode::NotFound
        );
        let e = att_error("read", 0x05);
        assert_eq!(e.protocol_error, Some(5));
        assert_eq!(
            e.message,
            "read: ATT error 0x05 (Insufficient Authentication)"
        );
    }
}
