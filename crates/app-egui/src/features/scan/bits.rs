//! Small presentational helpers shared by the scanner table and detail panel (including the
//! bits of `Badge` / `HexText` they need).

use ble_core::types::{AddressType, AdvType};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, RichText, Stroke,
    TextStyle, Ui, pos2, vec2,
};

use crate::i18n::{t, t_with};
use crate::model::fmt::format_hex_grouped;
use crate::model::scan::device::{DeviceKind, ManufacturerSource, ScanDevice};
use crate::theme::Palette;
use crate::widgets::BADGE_HEIGHT;
use crate::widgets::icons::{self, Icon};

/// Radar/scanner classification incl. the UI-only classes (`DisplayClass`; `Pinned` = pinned on
/// the radar, set by the detail panel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayClass {
    Connected,
    Connectable,
    Beacon,
    Other,
    Pinned,
}

impl DisplayClass {
    pub fn of(d: &ScanDevice, connected: bool) -> DisplayClass {
        if connected {
            return DisplayClass::Connected;
        }
        match d.kind() {
            DeviceKind::Beacon => DisplayClass::Beacon,
            DeviceKind::Connectable => DisplayClass::Connectable,
            DeviceKind::Other => DisplayClass::Other,
        }
    }

    pub fn color(self, p: &Palette) -> Color32 {
        match self {
            DisplayClass::Connected => p.ok,
            DisplayClass::Connectable => p.info,
            DisplayClass::Beacon => p.warn,
            DisplayClass::Other => p.fg_faint,
            DisplayClass::Pinned => p.err,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            DisplayClass::Connected => "radar.legend.connected",
            DisplayClass::Connectable => "radar.legend.connectable",
            DisplayClass::Beacon => "radar.legend.beacon",
            DisplayClass::Other => "radar.legend.other",
            DisplayClass::Pinned => "radar.legend.pinned",
        }
    }
}

/// Whether a Connect action is offered. With raw advertising the advert says whether the device
/// is connectable; without it the flag is unknown, so connecting is allowed and fails with a
/// proper error if the device refuses.
pub fn may_connect(d: &ScanDevice, raw_advertising: bool) -> bool {
    !raw_advertising || d.connectable
}

pub fn adv_type_key(a: AdvType) -> &'static str {
    match a {
        AdvType::ConnectableUndirected => "scan.advType.connectableUndirected",
        AdvType::ConnectableDirected => "scan.advType.connectableDirected",
        AdvType::ScannableUndirected => "scan.advType.scannableUndirected",
        AdvType::NonConnectableUndirected => "scan.advType.nonConnectableUndirected",
        AdvType::ScanResponse => "scan.advType.scanResponse",
        AdvType::Extended => "scan.advType.extended",
        AdvType::Unknown => "scan.advType.unknown",
    }
}

pub fn address_type_key(a: AddressType) -> &'static str {
    match a {
        AddressType::Public => "scan.addrType.public",
        AddressType::Random => "scan.addrType.random",
        AddressType::Unknown => "scan.addrType.unknown",
    }
}

/// The tooltip of an address cell: the type and what it means.
pub fn address_type_hint_key(a: AddressType) -> &'static str {
    match a {
        AddressType::Public => "scan.addrType.publicHint",
        AddressType::Random => "scan.addrType.randomHint",
        AddressType::Unknown => "scan.addrType.unknown",
    }
}

pub fn address_type_short_key(a: AddressType) -> &'static str {
    match a {
        AddressType::Public => "scan.addrType.publicShort",
        AddressType::Random => "scan.addrType.randomShort",
        AddressType::Unknown => "scan.addrType.unknownShort",
    }
}

/// RSSI colour band.
pub fn rssi_color(p: &Palette, rssi: f64) -> Color32 {
    if rssi >= -65.0 {
        p.ok
    } else if rssi >= -82.0 {
        p.warn
    } else {
        p.err
    }
}

/// "152 ms" / "1280 ms" / "–": always milliseconds, so one column has one unit.
pub fn format_interval(ms: Option<f64>) -> String {
    match ms {
        Some(v) if v.is_finite() => {
            format!("{} ms", v.round())
        }
        _ => "–".to_owned(),
    }
}

/// Explains where a manufacturer label comes from (tooltip / detail text).
pub fn manufacturer_source_text(src: ManufacturerSource) -> String {
    let hex = src.hex();
    match src {
        // Without the SIG table (public build) no ID is "not in the list": the list is absent.
        ManufacturerSource::CompanyId { known, .. }
            if known || !crate::names::SIG_TABLES_INCLUDED =>
        {
            t_with("scan.mfg.fromCompanyId", &[("id", &hex)])
        }
        ManufacturerSource::CompanyId { .. } => {
            t_with("scan.mfg.unknownCompanyId", &[("id", &hex)])
        }
        // The UUID gains its curated alias ("0xFEAA (Eddystone)"); the label stays the owner.
        ManufacturerSource::ServiceData { .. } => {
            t_with("scan.mfg.fromServiceData", &[("uuid", &src.detail())])
        }
        ManufacturerSource::ServiceUuid { .. } => {
            t_with("scan.mfg.fromServiceUuid", &[("uuid", &src.detail())])
        }
    }
}

/// The font of text `style` (small 11, body 13, monospace 12.5, heading 15: TXT-1) for text a
/// painter lays out itself.
pub fn font(painter: &Painter, style: TextStyle) -> FontId {
    style.resolve(&painter.ctx().global_style())
}

pub use crate::widgets::{badge, paint_badge};

/// Single-line text clipped to `max_w` with an ellipsis; returns the drawn width.
pub fn paint_text(
    painter: &Painter,
    pos: Pos2,
    anchor: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> f32 {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(1.0));
    let galley = painter.layout_job(job);
    let w = galley.size().x;
    let rect = anchor.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
    w
}

/// Badge with a leading dot (`ClassBadge`).
pub fn class_badge(ui: &mut Ui, p: &Palette, cls: DisplayClass) -> Response {
    let color = cls.color(p);
    let label = t(cls.label_key());
    let galley = ui.painter().layout_no_wrap(
        label.into_owned(),
        font(ui.painter(), TextStyle::Small),
        color,
    );
    let (rect, resp) = ui.allocate_exact_size(
        vec2(galley.size().x + 20.0, BADGE_HEIGHT),
        egui::Sense::hover(),
    );
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(2),
            color.gamma_multiply(0.14),
            Stroke::new(1.0, color.gamma_multiply(0.45)),
            egui::StrokeKind::Inside,
        );
        painter.circle_filled(pos2(rect.left() + 8.0, rect.center().y), 3.0, color);
        painter.galley(
            pos2(rect.left() + 15.0, rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
    }
    resp
}

/// Width of the signal bar of [`paint_rssi_bar`].
pub const RSSI_BAR_W: f32 = 40.0;
/// Space between the signal bar and its number.
pub const RSSI_BAR_GAP: f32 = 6.0;

/// Compact signal bar + number (`RssiBar`), right-aligned at `right_center`.
pub fn paint_rssi_bar(painter: &Painter, p: &Palette, right_center: Pos2, rssi: f64) {
    let f = ((rssi + 100.0) / 70.0).clamp(0.04, 1.0) as f32;
    let bar = Rect::from_min_size(
        pos2(right_center.x - RSSI_BAR_W, right_center.y - 3.0),
        vec2(RSSI_BAR_W, 6.0),
    );
    painter.rect_filled(bar, CornerRadius::same(3), p.surface_3);
    let fill = Rect::from_min_size(bar.min, vec2(RSSI_BAR_W * f, 6.0));
    painter.rect_filled(fill, CornerRadius::same(3), rssi_color(p, rssi));
    painter.text(
        pos2(bar.left() - RSSI_BAR_GAP, right_center.y),
        Align2::RIGHT_CENTER,
        format!("{}", rssi.round()),
        font(painter, TextStyle::Monospace),
        p.fg,
    );
}

/// Monospace HEX that wraps; "–" when empty (`HexText wrap`).
pub fn hex_text(ui: &mut Ui, p: &Palette, hex: &str, grouped: bool) {
    if hex.is_empty() {
        ui.label(RichText::new("–").monospace().color(p.fg_faint));
        return;
    }
    ui.add(
        egui::Label::new(
            RichText::new(format_hex_grouped(hex, grouped))
                .monospace()
                .color(p.fg),
        )
        .wrap()
        .selectable(true),
    );
}

/// Small monospace value label.
pub fn mono_label(ui: &mut Ui, p: &Palette, text: impl Into<String>) -> Response {
    ui.add(
        egui::Label::new(RichText::new(text.into()).monospace().color(p.fg))
            .wrap()
            .selectable(true),
    )
}

/// Faint small label.
pub fn faint(ui: &mut Ui, p: &Palette, text: impl Into<String>) -> Response {
    ui.add(egui::Label::new(RichText::new(text.into()).small().color(p.fg_faint)).wrap())
}

/// Small icon-only button, tooltip = `label`; greyed out when not
/// `enabled`.
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool) -> Response {
    ui.add_enabled_ui(enabled, |ui| icons::icon_button(ui, icon, label, false))
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_format() {
        assert_eq!(format_interval(None), "–");
        assert_eq!(format_interval(Some(152.4)), "152 ms");
        assert_eq!(format_interval(Some(1280.0)), "1280 ms");
        assert_eq!(format_interval(Some(f64::NAN)), "–");
    }
}
