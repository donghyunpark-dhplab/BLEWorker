//! Live RSSI time series for one device: raw samples as points,
//! smoothed RSSI as a line, last 600 samples. Drawn only when the detail panel is (re)painted,
//! i.e. when a batch arrives — no animation loop.

use eframe::egui::{self, RichText, Ui, vec2};
use egui_plot::{AxisHints, GridInput, GridMark, Line, Plot, PlotPoints, Points};

use crate::i18n::t;
use crate::model::fmt::format_time;
use crate::model::scan::ScanDevice;
use crate::theme::Palette;

const HEIGHT: f32 = 150.0;

/// y range like the uPlot scale: at least −100…−30, widened to whole tens.
fn y_range(min: f64, max: f64) -> (f64, f64) {
    let lo = if min.is_finite() {
        (min / 10.0).floor() * 10.0
    } else {
        -100.0
    };
    let hi = if max.is_finite() {
        (max / 10.0).ceil() * 10.0
    } else {
        -30.0
    };
    (lo.min(-100.0), hi.max(-30.0))
}

pub fn show(ui: &mut Ui, p: &Palette, d: &ScanDevice) {
    let mut raw = Vec::with_capacity(d.history.len());
    let mut smooth = Vec::with_capacity(d.history.len());
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for s in d.history.iter() {
        let x = s.ts_ms / 1000.0;
        raw.push([x, f64::from(s.raw)]);
        smooth.push([x, f64::from(s.smooth)]);
        lo = lo.min(f64::from(s.raw)).min(f64::from(s.smooth));
        hi = hi.max(f64::from(s.raw)).max(f64::from(s.smooth));
    }
    let (y0, y1) = y_range(lo, hi);
    let x0 = raw.first().map_or(0.0, |v| v[0]);
    let x1 = raw.last().map_or(1.0, |v| v[0]).max(x0 + 1.0);

    let font = egui::TextStyle::Small.resolve(ui.style());
    let x_axis = AxisHints::new_x()
        .formatter(|m: GridMark, _r| {
            let s = format_time(m.value * 1000.0);
            s.get(..8).unwrap_or(&s).to_owned()
        })
        .tick_label_font(font.clone())
        .tick_label_color(p.fg_faint);
    let y_axis = AxisHints::new_y()
        .formatter(|m: GridMark, _r| format!("{}", m.value.round()))
        .tick_label_font(font)
        .tick_label_color(p.fg_faint)
        .min_thickness(30.0);

    Plot::new(("scan_rssi_chart", &d.address))
        .height(HEIGHT)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .show_x(false)
        .show_y(false)
        .show_background(false)
        .grid_color(p.line)
        .custom_x_axes(vec![x_axis])
        .custom_y_axes(vec![y_axis])
        // dB grid: lines every 10 dB, labels every 20 dB.
        .y_grid_spacer(|input: GridInput| {
            let (lo, hi) = input.bounds;
            let first = (lo / 10.0).ceil() as i64;
            let last = (hi / 10.0).floor() as i64;
            let marks: Vec<GridMark> = (first..=last)
                .map(|k| GridMark {
                    value: (k * 10) as f64,
                    step_size: if k % 2 == 0 { 20.0 } else { 10.0 },
                })
                .collect();
            marks
        })
        .show(ui, |pu| {
            pu.set_plot_bounds_x(x0..=x1);
            pu.set_plot_bounds_y(y0..=y1);
            pu.points(
                Points::new(t("scan.detail.chartRaw"), PlotPoints::new(raw))
                    .radius(1.5)
                    .color(p.info.gamma_multiply(0.75))
                    .allow_hover(false),
            );
            pu.line(
                Line::new(t("scan.detail.chartSmooth"), PlotPoints::new(smooth))
                    .width(1.6)
                    .color(p.accent)
                    .allow_hover(false),
            );
        });

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (r, _) = ui.allocate_exact_size(vec2(6.0, 6.0), egui::Sense::hover());
        ui.painter().circle_filled(r.center(), 3.0, p.info);
        ui.label(
            RichText::new(t("scan.detail.chartRaw"))
                .small()
                .color(p.fg_muted),
        );
        ui.add_space(8.0);
        let (r, _) = ui.allocate_exact_size(vec2(12.0, 6.0), egui::Sense::hover());
        ui.painter()
            .hline(r.x_range(), r.center().y, egui::Stroke::new(2.0, p.accent));
        ui.label(
            RichText::new(t("scan.detail.chartSmooth"))
                .small()
                .color(p.fg_muted),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(t("scan.detail.chartWindow"))
                    .small()
                    .color(p.fg_faint),
            );
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn y_range_like_uplot() {
        assert_eq!(y_range(-71.0, -48.0), (-100.0, -30.0));
        assert_eq!(y_range(-104.0, -22.0), (-110.0, -20.0));
        assert_eq!(y_range(f64::INFINITY, f64::NEG_INFINITY), (-100.0, -30.0));
    }
}
