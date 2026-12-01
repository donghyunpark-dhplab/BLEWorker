//! The virtual devices: 18 advertisers with moving RSSI
//! and varied advertising — connectable devices with scan responses, iBeacon, AltBeacon,
//! Eddystone UID/URL/TLM, extended advertising (only received with `extended`), named and
//! unnamed devices, manufacturer data, service data, Tx Power, appearance, a tag that comes
//! and goes, and a device that walks away and back (its connection drops when out of range).

use crate::addr::BtAddr;
use crate::types::{AddressType, AdvType};

use super::adv::{
    Section, appearance, be16, be32, broadcast_name, complete_name, device_name, flags, mfg,
    short_name, svc_data16, tx_power, uuids16, uuids128,
};

/// Advertisement payload at `t_s` seconds for the `count`-th advertising event.
pub(crate) type AdvFn = fn(t_s: f64, count: u32) -> Vec<Section>;
/// Scan response payload at `t_s` seconds.
pub(crate) type RspFn = fn(t_s: f64) -> Vec<Section>;

/// Distance (m) over time: `base + amp·sin(2πt/period + phase)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Motion {
    pub base: f64,
    pub amp: f64,
    pub period_s: f64,
    pub phase: f64,
}

impl Motion {
    pub(crate) fn distance_at(&self, t_s: f64) -> f64 {
        (self.base + self.amp * (std::f64::consts::TAU * t_s / self.period_s + self.phase).sin())
            .max(0.1)
    }
}

/// Visible for `on` s, then gone for `off` s (cycle shifted by `offset`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Presence {
    pub on: f64,
    pub off: f64,
    pub offset: f64,
}

/// What a device advertises.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Payload {
    Fixed(AdvFn),
    /// Load-test device number `n` (see [`stress`]).
    Stress(u32),
}

#[derive(Debug, Clone)]
pub(crate) struct DeviceDef {
    pub address: BtAddr,
    pub address_type: AddressType,
    pub adv_type: AdvType,
    pub connectable: bool,
    /// Mean advertising interval (ms); 0–10 ms random advDelay is added per event.
    pub interval_ms: f64,
    /// RSSI at 1 m (consistent with any advertised Tx Power: pRef ≈ txPower − 41).
    pub p_ref: f64,
    /// Path loss exponent.
    pub n: f64,
    pub motion: Motion,
    pub presence: Option<Presence>,
    pub adv: Payload,
    /// Scan response payload (active scans, scannable devices only).
    pub rsp: Option<RspFn>,
    /// Occasionally fails connects (25 %) and GATT requests (3 %, ATT 0x0E).
    pub flaky: bool,
    /// The link drops when the device is farther than this (m).
    pub link_range_m: Option<f64>,
}

impl DeviceDef {
    /// Advertisement payload at `t_s` seconds for the `count`-th advertising event.
    pub(crate) fn advert(&self, t_s: f64, count: u32) -> Vec<Section> {
        match self.adv {
            Payload::Fixed(f) => f(t_s, count),
            Payload::Stress(i) => {
                let mut v = vec![flags(0x06)];
                if i % 3 != 0 {
                    v.push(complete_name(&format!("Stress {i}")));
                }
                v.push(mfg(0x0059, &[i as u8, (i >> 8) as u8]));
                v
            }
        }
    }

    pub(crate) fn visible(&self, t_s: f64) -> bool {
        match self.presence {
            None => true,
            Some(p) => (t_s + p.offset).rem_euclid(p.on + p.off) < p.on,
        }
    }

    /// Advertised name used as the GATT Device Name.
    pub(crate) fn name(&self) -> Option<String> {
        let mut s = self.advert(0.0, 0);
        if let Some(rsp) = self.rsp {
            s.extend(rsp(0.0));
        }
        device_name(&s)
    }

    pub(crate) fn in_range(&self, t_s: f64) -> bool {
        self.link_range_m
            .is_none_or(|r| self.motion.distance_at(t_s) <= r)
    }
}

const IB_UUID: [u8; 16] = [
    0xE2, 0xC5, 0x6D, 0xB5, 0xDF, 0xFB, 0x48, 0xD2, 0xB0, 0x60, 0xD0, 0xF5, 0xA7, 0x10, 0x96, 0xE0,
];
const NUS: u128 = 0x6e40_0001_b5a3_f393_e0a9_e50e_24dc_ca9e;

struct D {
    address: [u8; 6],
    address_type: AddressType,
    adv_type: AdvType,
    connectable: bool,
    interval_ms: f64,
    p_ref: f64,
    motion: (f64, f64, f64, f64),
    adv: AdvFn,
    rsp: Option<RspFn>,
}

impl D {
    fn build(self) -> DeviceDef {
        let (base, amp, period_s, phase) = self.motion;
        DeviceDef {
            address: BtAddr::from_bytes(self.address),
            address_type: self.address_type,
            adv_type: self.adv_type,
            connectable: self.connectable,
            interval_ms: self.interval_ms,
            p_ref: self.p_ref,
            n: 2.4,
            motion: Motion {
                base,
                amp,
                period_s,
                phase,
            },
            presence: None,
            adv: Payload::Fixed(self.adv),
            rsp: self.rsp,
            flaky: false,
            link_range_m: None,
        }
    }
}

fn cat(v: &[&[u8]]) -> Vec<u8> {
    v.iter().flat_map(|s| s.iter().copied()).collect()
}

use AddressType::{Public, Random};
use AdvType::{
    ConnectableUndirected as Conn, Extended as Ext, NonConnectableUndirected as NonConn,
};

/// The catalog, in a fixed order.
pub(crate) fn catalog() -> Vec<DeviceDef> {
    let mut v = vec![
        D {
            address: [0xD4, 0x3B, 0x7A, 0x12, 0xC8, 0x01],
            address_type: Random,
            adv_type: Conn,
            connectable: true,
            interval_ms: 152.5,
            p_ref: -55.0,
            motion: (1.2, 0.4, 25.0, 0.0),
            adv: |_, _| {
                vec![
                    flags(0x06),
                    complete_name("BLW Heart Rate"),
                    uuids16(&[0x180d, 0x180f]),
                    tx_power(-14),
                ]
            },
            rsp: Some(|_| vec![mfg(0x0059, &[0x01, 0x02, 0x10, 0x00])]),
        }
        .build(),
        // index 1: flaky (see below)
        D {
            address: [0xE8, 0x1C, 0x4D, 0x90, 0x21, 0x7F],
            address_type: Random,
            adv_type: Conn,
            connectable: true,
            interval_ms: 1000.0,
            p_ref: -59.0,
            motion: (3.5, 0.8, 60.0, 1.0),
            adv: |t, _| {
                // ESS service data: temperature in 0.01 °C, slowly varying.
                let temp = ((21.5 + (t / 30.0).sin() * 1.5) * 100.0).round() as i16;
                vec![
                    flags(0x06),
                    short_name("Thermo"),
                    uuids16(&[0x181a]),
                    svc_data16(0x181a, &temp.to_le_bytes()),
                ]
            },
            rsp: Some(|_| vec![complete_name("Thermo-01 Living Room"), tx_power(-18)]),
        }
        .build(),
        D {
            address: [0xC2, 0x00, 0x5B, 0x3A, 0x77, 0x10],
            address_type: Random,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 100.0,
            p_ref: -59.0,
            motion: (2.0, 0.3, 40.0, 2.0),
            // iBeacon, measured power -59 dBm (0xC5).
            adv: |_, _| {
                vec![
                    flags(0x04),
                    mfg(
                        0x004c,
                        &cat(&[&[0x02, 0x15], &IB_UUID, &be16(1), &be16(42), &[0xc5]]),
                    ),
                ]
            },
            rsp: None,
        }
        .build(),
        D {
            address: [0xF1, 0x62, 0x09, 0xAB, 0x4E, 0x33],
            address_type: Random,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 1000.0,
            p_ref: -59.0,
            motion: (6.0, 1.5, 80.0, 0.5),
            // Eddystone: UID frames, every 5th advert a TLM frame.
            adv: |t, count| {
                if count % 5 == 4 {
                    let temp = ((22.0 + (t / 50.0).sin()) * 256.0).round() as i32 as u16;
                    let tlm = cat(&[
                        &[0x20, 0x00],
                        &be16(2950),
                        &be16(temp),
                        &be32(count),
                        &be32((t * 10.0) as u32 + 864_000),
                    ]);
                    return vec![flags(0x06), uuids16(&[0xfeaa]), svc_data16(0xfeaa, &tlm)];
                }
                let uid = [
                    0x00, 0xee, 0x8b, 0x0c, 0xa7, 0x50, 0xe7, 0xa1, 0x3e, 0x4d, 0x0b, 0x12, 0x00,
                    0x00, 0x00, 0x00, 0x00, 0x2a, 0x00, 0x00,
                ];
                vec![flags(0x06), uuids16(&[0xfeaa]), svc_data16(0xfeaa, &uid)]
            },
            rsp: None,
        }
        .build(),
        D {
            address: [0xDA, 0x7E, 0x31, 0x5C, 0x02, 0x9B],
            address_type: Random,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 1000.0,
            p_ref: -59.0,
            motion: (9.0, 2.0, 70.0, 3.0),
            // Eddystone-URL https://example.com/ble
            adv: |_, _| {
                let url = cat(&[&[0x10, 0xF2, 0x03], b"example", &[0x00], b"ble"]);
                vec![flags(0x06), uuids16(&[0xfeaa]), svc_data16(0xfeaa, &url)]
            },
            rsp: None,
        }
        .build(),
        D {
            address: [0xCB, 0x4F, 0x88, 0xE0, 0x16, 0xA2],
            address_type: Random,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 350.0,
            p_ref: -59.0,
            motion: (4.5, 1.0, 50.0, 4.0),
            // AltBeacon, reference RSSI -63 dBm.
            adv: |_, _| {
                vec![
                    flags(0x04),
                    mfg(
                        0x0118,
                        &cat(&[
                            &[0xBE, 0xAC],
                            &IB_UUID,
                            &be16(7),
                            &be16(1001),
                            &[0xc1, 0x00],
                        ]),
                    ),
                ]
            },
            rsp: None,
        }
        .build(),
        D {
            address: [0x5E, 0xA1, 0x9C, 0x44, 0x0B, 0xD7],
            address_type: Random,
            adv_type: Conn,
            connectable: true,
            interval_ms: 300.0,
            p_ref: -53.0,
            motion: (1.8, 0.6, 35.0, 5.0),
            // Unnamed phone: Apple "nearby"-style payload, Tx Power.
            adv: |t, _| {
                vec![
                    flags(0x1a),
                    mfg(
                        0x004c,
                        &[0x10, 0x05, 0x01, 0x18, 0x6e, t as u32 as u8, 0x21],
                    ),
                    tx_power(-12),
                ]
            },
            rsp: Some(|_| vec![]),
        }
        .build(),
        D {
            address: [0x7A, 0x30, 0xE2, 0x9F, 0x11, 0xC4],
            address_type: Random,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 1000.0,
            p_ref: -59.0,
            motion: (2.6, 0.2, 90.0, 0.0),
            // Microsoft payload (unnamed), as seen from nearby Windows PCs.
            adv: |_, _| {
                vec![mfg(
                    0x0006,
                    &[
                        0x01, 0x09, 0x20, 0x02, 0x9c, 0x3a, 0xd1, 0x0e, 0x57, 0x4a, 0x88, 0x61,
                        0x2f, 0x33, 0x90, 0x1b,
                    ],
                )]
            },
            rsp: None,
        }
        .build(),
        D {
            address: [0x00, 0x00, 0x5E, 0x00, 0x53, 0x01],
            address_type: Public,
            adv_type: Conn,
            connectable: true,
            interval_ms: 200.0,
            p_ref: -52.0,
            motion: (0.6, 0.25, 20.0, 1.5),
            adv: |_, _| {
                vec![
                    flags(0x06),
                    short_name("NUS"),
                    uuids128(&[NUS]),
                    tx_power(-11),
                ]
            },
            rsp: Some(|_| vec![complete_name("NUS Dev Board")]),
        }
        .build(),
        D {
            address: [0xCC, 0x08, 0x41, 0xB2, 0x9D, 0x5A],
            address_type: Random,
            adv_type: Conn,
            connectable: true,
            interval_ms: 45.0,
            p_ref: -59.0,
            motion: (1.0, 0.15, 30.0, 2.5),
            // HID keyboard in limited discoverable mode.
            adv: |_, _| {
                vec![
                    flags(0x05),
                    appearance(0x03c1),
                    uuids16(&[0x1812, 0x180f]),
                    complete_name("Keyboard K7"),
                ]
            },
            rsp: Some(|_| vec![mfg(0x0002, &[0x00, 0x01])]),
        }
        .build(),
        D {
            address: [0xE4, 0x5D, 0x02, 0x7B, 0xA0, 0x19],
            address_type: Random,
            adv_type: Ext,
            connectable: false,
            interval_ms: 100.0,
            p_ref: -59.0,
            motion: (5.0, 1.0, 45.0, 0.2),
            // LE Audio broadcast source (extended advertising only).
            adv: |_, _| {
                vec![
                    svc_data16(0x1852, &[0x3a, 0x7c, 0x11]),
                    broadcast_name("Lobby TV Audio"),
                    appearance(0x0841),
                ]
            },
            rsp: None,
        }
        .build(),
        D {
            address: [0xD9, 0x84, 0x6F, 0xC3, 0x55, 0xE2],
            address_type: Random,
            adv_type: Ext,
            connectable: true,
            interval_ms: 200.0,
            p_ref: -59.0,
            motion: (2.2, 0.5, 55.0, 3.3),
            // Extended connectable advertiser with a payload > 31 bytes.
            adv: |_, count| {
                let mut data = vec![0xa0];
                data.extend((0..40u32).map(|i| (i * 7 + count) as u8));
                vec![
                    flags(0x06),
                    complete_name("ExtAdv Sensor Node 42"),
                    mfg(0x0059, &data),
                    tx_power(-18),
                ]
            },
            rsp: None,
        }
        .build(),
        // index 12: comes and goes (see below)
        D {
            address: [0xC7, 0x91, 0x2E, 0x08, 0xBB, 0x46],
            address_type: Random,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 250.0,
            p_ref: -59.0,
            motion: (18.0, 4.0, 60.0, 1.1),
            adv: |_, _| vec![flags(0x04), complete_name("Far Tag"), tx_power(-18)],
            rsp: None,
        }
        .build(),
        D {
            address: [0x6B, 0x12, 0xA5, 0xF8, 0x3D, 0x70],
            address_type: Random,
            adv_type: Conn,
            connectable: true,
            interval_ms: 250.0,
            p_ref: -59.0,
            motion: (3.0, 0.7, 42.0, 2.2),
            adv: |_, _| {
                vec![
                    flags(0x1a),
                    mfg(
                        0x0075,
                        &[
                            0x42, 0x04, 0x01, 0x80, 0x66, 0x6b, 0x12, 0xa5, 0xf8, 0x3d, 0x70, 0x01,
                        ],
                    ),
                ]
            },
            rsp: None,
        }
        .build(),
        // index 14: walks from 0.5 m to 15 m and back (see below)
        D {
            address: [0xE2, 0x6C, 0x93, 0xD1, 0x07, 0x5F],
            address_type: Random,
            adv_type: Conn,
            connectable: true,
            interval_ms: 200.0,
            p_ref: -59.0,
            motion: (7.75, 7.25, 50.0, -std::f64::consts::FRAC_PI_2),
            adv: |_, _| {
                vec![
                    flags(0x06),
                    complete_name("Walker"),
                    uuids16(&[0x1814]),
                    tx_power(-18),
                ]
            },
            rsp: Some(|_| vec![mfg(0x0087, &[0x01, 0x23, 0x45])]),
        }
        .build(),
        D {
            address: [0xF5, 0x3A, 0x70, 0x9E, 0xC1, 0x08],
            address_type: Random,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 1285.0,
            p_ref: -59.0,
            motion: (2.8, 0.4, 100.0, 4.4),
            // Ruuvi data format 5 (temperature/humidity/pressure/acceleration/... + MAC).
            adv: |t, count| {
                let temp = ((20.0 + (t / 40.0).sin()) * 200.0).round() as i32 as u16;
                let df5 = cat(&[
                    &[0x05],
                    &be16(temp),
                    &be16(16000),
                    &be16((101_325 - 50_000) as u16),
                    &[0x00, 0x04, 0xff, 0xfc, 0x04, 0x0c, 0xac, 0x36, count as u8],
                    &be16(count as u16),
                    &[0xf5, 0x3a, 0x70, 0x9e, 0xc1, 0x08],
                ]);
                vec![flags(0x06), mfg(0x0499, &df5)]
            },
            rsp: None,
        }
        .build(),
        D {
            address: [0xC0, 0xAD, 0x52, 0x16, 0xE9, 0x3B],
            address_type: Random,
            adv_type: Conn,
            connectable: true,
            interval_ms: 500.0,
            p_ref: -59.0,
            motion: (1.5, 0.5, 33.0, 0.9),
            adv: |_, _| {
                vec![
                    flags(0x06),
                    complete_name("FR-Watch"),
                    uuids16(&[0x180d]),
                    appearance(0x00c1),
                ]
            },
            rsp: Some(|_| vec![mfg(0x0087, &[0x06, 0x00, 0x3f])]),
        }
        .build(),
        D {
            address: [0x00, 0x00, 0x5E, 0x00, 0x53, 0x02],
            address_type: Public,
            adv_type: NonConn,
            connectable: false,
            interval_ms: 1000.0,
            p_ref: -59.0,
            motion: (4.0, 0.3, 75.0, 2.8),
            // Xiaomi service data (0xFE95), unnamed.
            adv: |_, count| {
                vec![
                    flags(0x06),
                    svc_data16(
                        0xfe95,
                        &[
                            0x50,
                            0x20,
                            0xaa,
                            0x01,
                            count as u8,
                            0x02,
                            0x53,
                            0x00,
                            0x5e,
                            0x00,
                            0x00,
                            0x0d,
                            0x10,
                            0x04,
                            0xd2,
                            0x00,
                            0x2c,
                            0x01,
                        ],
                    ),
                ]
            },
            rsp: None,
        }
        .build(),
    ];
    // Special behaviours.
    v[1].flaky = true;
    v[12].presence = Some(Presence {
        on: 25.0,
        off: 20.0,
        offset: 5.0,
    });
    v[14].link_range_m = Some(12.5);
    v
}

/// Most load-test devices [`stress`] creates (their addresses stay unique and disjoint from
/// the catalog).
pub(crate) const MAX_STRESS: u32 = 1000;

/// `n` load-test devices: about 2.6
/// adverts/s each before packet loss, so 200 of them plus the catalog give roughly 500
/// received adverts/s. Two thirds are
/// named, three quarters connectable (generic virtual GATT). Addresses are
/// `C2|hi<<2:lo:5A:17:..:..` (bit 0x02 set, so locally administered and never an IEEE OUI); no
/// catalog device has `5A` as its third byte.
pub(crate) fn stress(n: u32) -> Vec<DeviceDef> {
    (0..n.min(MAX_STRESS))
        .map(|i| {
            let connectable = i % 4 != 0;
            DeviceDef {
                address: BtAddr::from_bytes([
                    0xC2 | ((i >> 8) as u8) << 2,
                    i as u8,
                    0x5A,
                    0x17,
                    i.wrapping_mul(37) as u8,
                    i.wrapping_mul(101) as u8,
                ]),
                address_type: Random,
                adv_type: if connectable { Conn } else { NonConn },
                connectable,
                // Short intervals: the far ones lose many packets, and the target is ~500 received
                // adverts/s in total for 200 devices.
                interval_ms: f64::from(320 + (i % 7) * 20),
                p_ref: -59.0,
                n: 2.4,
                motion: Motion {
                    base: f64::from(1 + i % 40),
                    amp: 0.5 + f64::from(i % 5) * 0.3,
                    period_s: f64::from(20 + i % 30),
                    phase: f64::from(i),
                },
                presence: None,
                adv: Payload::Stress(i),
                rsp: None,
                flaky: false,
                link_range_m: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_sane() {
        let c = catalog();
        assert!((12..=20).contains(&c.len()));
        let mut addrs: Vec<_> = c.iter().map(|d| d.address).collect();
        addrs.sort();
        addrs.dedup();
        assert_eq!(addrs.len(), c.len(), "duplicate addresses");
        assert_eq!(c[1].name().as_deref(), Some("Thermo-01 Living Room"));
        assert_eq!(c[10].name().as_deref(), Some("Lobby TV Audio"));
        assert_eq!(c[14].name().as_deref(), Some("Walker"));
        assert!(c[1].flaky);
        // Far Tag: visible at t=0, gone at t=21.
        assert!(c[12].visible(0.0));
        assert!(!c[12].visible(21.0));
        // Walker: near at t=0, out of range at t=25.
        assert!(c[14].in_range(0.0));
        assert!(!c[14].in_range(25.0));
        let st = stress(MAX_STRESS + 5);
        assert_eq!(st.len(), MAX_STRESS as usize);
        let mut all: Vec<_> = c.iter().chain(&st).map(|d| d.address).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), c.len() + st.len(), "stress addresses collide");
        assert_eq!(st[1].name().as_deref(), Some("Stress 1"));
        assert_eq!(st[0].name(), None);
        assert!(!st[0].connectable && st[1].connectable);
        for d in &c {
            assert!(d.advert(1.0, 4).iter().all(|(_, data)| data.len() <= 251));
        }
    }
}
