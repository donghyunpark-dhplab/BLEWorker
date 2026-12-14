//! The pages in a 760-pixel window: nothing is cut at the right edge.
//!
//! Every page is drawn on a screen as wide as the 760-pixel window minus the navigation rail (77),
//! with the text 1.0, 1.15 and 1.3 times as large and in both languages
//! ([`assert_fits`](crate::widgets::test_util::assert_fits)), and every shape must end inside it.
//! A page whose table scrolls sideways on purpose says so where it draws it (its rows are in a
//! scroll area with a viewport narrower than the screen, or in the rectangle the test gives).
//! The pages whose state is private (macros, peripheral, definitions, the log dock) have their
//! test next to them.

use std::sync::atomic::{AtomicU64, Ordering};

use ble_core::types::{
    AddressType, AdvReport, AdvType, CharProperty, ConnectionInfo, ConnectionState,
    GattCharacteristic, GattDescriptor, GattService, ManufacturerData,
};
use eframe::egui;

use crate::bridge::{Backend, Bridge};
use crate::model::Model;
use crate::widgets::test_util::assert_fits;

/// The width of the page area of a 760-pixel window.
pub const PAGE_W: f32 = 760.0 - 77.0;
/// Its height (a 720-pixel window without the status bar).
pub const PAGE_H: f32 = 680.0;

/// A bridge to the null backend with a data folder of its own.
pub fn bridge(ctx: &egui::Context) -> Bridge {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "app-egui-fit-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    Bridge::start(dir, ctx.clone(), Backend::Null).expect("bridge")
}

fn report(address: &str, name: Option<&str>, rssi: i16) -> AdvReport {
    AdvReport {
        address: address.into(),
        address_type: AddressType::Random,
        rssi,
        tx_power: Some(-12),
        ts_ms: 1000.0,
        adv_type: AdvType::ConnectableUndirected,
        connectable: true,
        local_name: name.map(str::to_owned),
        service_uuids: vec!["0000180d-0000-1000-8000-00805f9b34fb".into()],
        manufacturer_data: vec![ManufacturerData {
            company_id: 0x004c,
            data: "0215E2C56DB5DFFB48D2B060D0F5A71096E0000100FFC3".into(),
        }],
        service_data: vec![],
        sections: vec![],
    }
}

/// A model with a few scanned devices, the first one selected.
pub fn scanned() -> Model {
    let mut model = Model::default();
    model.scan.apply_batch(vec![
        report("AA:BB:CC:DD:EE:01", Some("Heart Rate Monitor Pro"), -48),
        report("AA:BB:CC:DD:EE:02", None, -70),
        report("AA:BB:CC:DD:EE:03", Some("Thermometer"), -85),
    ]);
    model.ui.selected_address = Some("AA:BB:CC:DD:EE:01".into());
    model
}

#[test]
fn the_scanner_fits_760() {
    // The device table scrolls sideways on purpose (its header and three rows are in this
    // rectangle); everything else of the page, the detail pane included, is checked.
    let table = egui::Rect::from_min_max(egui::pos2(0.0, 150.0), egui::pos2(4000.0, 290.0));
    assert_fits("scanner", PAGE_W, PAGE_H, Some(table), |ctx| {
        let bridge = bridge(ctx);
        let mut model = scanned();
        let mut page = crate::features::scan::ScanPage::default();
        move |ui| page.show(ui, &bridge, &mut model)
    });
}

#[test]
fn the_radar_fits_760() {
    assert_fits("radar", PAGE_W, PAGE_H, None, |ctx| {
        let bridge = bridge(ctx);
        let mut model = scanned();
        let mut scan = crate::features::scan::ScanPage::default();
        let mut page = crate::features::radar::RadarPage::default();
        move |ui| page.show(ui, &bridge, &mut model, &mut scan)
    });
}

#[test]
fn the_settings_fit_760() {
    assert_fits("settings", PAGE_W, PAGE_H, None, |_| {
        let radar = crate::model::radar::RadarPrefs::default();
        move |ui| {
            let view = crate::features::settings::SettingsView {
                locale: crate::i18n::locale(),
                theme: crate::model::ui::ThemePreference::Light,
                data_dir: "C:\\Users\\someone\\AppData\\Roaming\\DHPLab\\BLEWorker",
                log_capacity: 50_000,
                log_capacity_busy: false,
                opening_folder: false,
                backend: Some("BlueZ 5.85".into()),
                radar: &radar,
            };
            let _ = crate::features::settings::show(ui, &view);
        }
    });
}

const ADDRESS: &str = "00:00:5E:00:53:01";

pub fn connected_model(select: u16) -> Model {
    let chr = |uuid: &str, handle: u16, props: Vec<CharProperty>| GattCharacteristic {
        uuid: uuid.into(),
        handle,
        properties: props,
        descriptors: vec![GattDescriptor {
            uuid: "00002902-0000-1000-8000-00805f9b34fb".into(),
            handle: handle + 1,
        }],
        user_description: None,
    };
    let mut model = Model::default();
    model.conn.apply(ConnectionInfo {
        address: ADDRESS.into(),
        name: Some("NUS Dev Board With A Long Name".into()),
        state: ConnectionState::Connected,
        mtu: Some(247),
        paired: false,
        services: Some(vec![GattService {
            uuid: "7e2a0001-5c3b-4f7e-9b1a-0d4c3e2f1a00".into(),
            handle: 1,
            characteristics: vec![
                chr(
                    "00002a24-0000-1000-8000-00805f9b34fb",
                    3,
                    vec![CharProperty::Read],
                ),
                chr(
                    "7e2a0002-5c3b-4f7e-9b1a-0d4c3e2f1a00",
                    6,
                    vec![CharProperty::Write, CharProperty::WriteWithoutResponse],
                ),
                chr(
                    "7e2a0003-5c3b-4f7e-9b1a-0d4c3e2f1a00",
                    9,
                    vec![CharProperty::Notify, CharProperty::Indicate],
                ),
            ],
        }]),
    });
    model.conn.select(Some(ADDRESS));
    model.conn.select_handle(ADDRESS, Some(select));
    model
}

fn gatt_fits(what: &str, handle: u16) {
    assert_fits(what, PAGE_W, PAGE_H, None, |ctx| {
        let bridge = bridge(ctx);
        let mut model = connected_model(handle);
        let mut page = crate::features::gatt::GattPage::new(true);
        move |ui| page.show(ui, &bridge, &mut model)
    });
}

#[test]
fn a_readable_characteristic_fits_760() {
    gatt_fits("connection, Read", 3);
}

#[test]
fn a_writable_characteristic_fits_760() {
    gatt_fits("connection, Write", 6);
}

#[test]
fn a_notifying_characteristic_fits_760() {
    gatt_fits("connection, Notify", 9);
}

/// The radar keeps a least size: in a window where the page leaves it little room (here 400 high
/// with the toolbar and the filters above it) the circle is no smaller than 240 across and the
/// page scrolls instead.
#[test]
fn the_radar_circle_keeps_a_least_size() {
    let ctx = crate::widgets::test_util::test_ctx();
    let bridge = bridge(&ctx);
    let mut model = scanned();
    let mut scan = crate::features::scan::ScanPage::default();
    let mut page = crate::features::radar::RadarPage::default();
    let mut widest = 0.0_f32;
    for _ in 0..6 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(PAGE_W, 400.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            page.show(ui, &bridge, &mut model, &mut scan);
        });
        out.textures_delta.clear();
        widest = 0.0;
        crate::widgets::test_util::for_each_shape(&out, &mut |s| {
            if let egui::Shape::Circle(c) = s {
                widest = widest.max(c.radius * 2.0);
            }
        });
    }
    assert!(widest >= 240.0, "the radar circle is {widest} across");
}

/// Definitions with two UUID names and a parser of four fields.
pub fn definitions() -> ble_core::types::Definitions {
    serde_json::from_value(serde_json::json!({
        "uuidNames": [
            { "uuid": "7e2a0001-5c3b-4f7e-9b1a-0d4c3e2f1a00", "name": "UART", "kind": "service" },
            { "uuid": "7e2a0002-5c3b-4f7e-9b1a-0d4c3e2f1a00", "name": "UART RX", "kind": "characteristic" }
        ],
        "parsers": [{
            "id": "p1", "name": "Heart rate", "charUuid": "00002a37-0000-1000-8000-00805f9b34fb",
            "ops": ["read", "notify", "notifySent", "descRead"], "endian": "le",
            "fields": [
                { "name": "flags", "type": "u8", "mask": 15, "shift": 1 },
                { "name": "bpm", "type": "u16", "scale": 0.5, "offset": 1.5, "unit": "bpm" },
                { "name": "mode", "type": "u8", "enum": { "0": "off", "1": "on" } },
                { "name": "label", "type": "utf8", "length": 8 }
            ]
        }]
    }))
    .expect("definitions")
}
