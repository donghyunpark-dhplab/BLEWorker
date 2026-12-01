//! The product app icon (DHPLab's own artwork, `assets/app-icon/README.md`).
//!
//! The window icon is the delivered `bleworker-icon-256.png`, embedded as is and decoded with
//! `eframe::icon_data::from_png_bytes` (the `image` crate eframe already depends on, PNG only; no
//! extra crate). The delivered PNG/ICO files are never re-rendered from the SVGs.

use eframe::egui::{self, ColorImage, Context, IconData, Id, TextureHandle, TextureOptions};
use eframe::emath::GuiRounding as _;

/// 256 px RGBA PNG exactly as delivered. winit scales it for the title bar / task switcher.
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../assets/app-icon/bleworker-icon-256.png");

/// The window icon; `None` (logged) if the embedded PNG cannot be decoded, in which case eframe
/// shows its own default icon.
pub fn window_icon() -> Option<IconData> {
    match eframe::icon_data::from_png_bytes(WINDOW_ICON_PNG) {
        Ok(icon) => Some(icon),
        Err(e) => {
            tracing::warn!("cannot decode the embedded app icon: {e}");
            None
        }
    }
}

/// The delivered PNGs that suit small UI sizes, smallest first (`(edge in px, bytes)`). Used
/// as delivered: the 16/24 px images are a simplified drawing, never a scaled-down master.
const UI_PNGS: [(u32, &[u8]); 4] = [
    (
        24,
        include_bytes!("../assets/app-icon/bleworker-icon-24.png"),
    ),
    (
        32,
        include_bytes!("../assets/app-icon/bleworker-icon-32.png"),
    ),
    (
        48,
        include_bytes!("../assets/app-icon/bleworker-icon-48.png"),
    ),
    (
        64,
        include_bytes!("../assets/app-icon/bleworker-icon-64.png"),
    ),
];

/// Index into [`UI_PNGS`]: the smallest image at least `logical * pixels_per_point` physical
/// pixels wide (so it is only ever scaled down); the largest one if none is big enough.
fn ui_png_index(logical: f32, pixels_per_point: f32) -> usize {
    let wanted = logical * pixels_per_point;
    UI_PNGS
        .iter()
        .position(|(edge, _)| *edge as f32 >= wanted - 1e-3)
        .unwrap_or(UI_PNGS.len() - 1)
}

/// The icon texture for showing it `logical` points wide at the context's current
/// `pixels_per_point`. Each PNG is decoded and uploaded once (lazily) and kept in the context's
/// memory, so later frames only look it up. `None` (logged once) if decoding fails.
pub fn ui_texture(ctx: &Context, logical: f32) -> Option<TextureHandle> {
    let index = ui_png_index(logical, ctx.pixels_per_point());
    let id = Id::unique(("bleworker-app-icon", index));
    if let Some(cached) = ctx.data(|d| d.get_temp::<Option<TextureHandle>>(id)) {
        return cached;
    }
    let (edge, bytes) = UI_PNGS[index];
    let texture = match eframe::icon_data::from_png_bytes(bytes) {
        Ok(icon) => {
            let image = ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            Some(ctx.load_texture(format!("app-icon-{edge}"), image, TextureOptions::LINEAR))
        }
        Err(e) => {
            tracing::warn!("cannot decode the embedded {edge} px app icon: {e}");
            None
        }
    };
    ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
    texture
}

/// Paints the icon `size` points wide, centred on `center` and snapped to whole physical
/// pixels (a 24 px image at 1x then maps one to one).
pub fn paint_ui_icon(painter: &egui::Painter, center: egui::Pos2, size: f32) {
    let Some(texture) = ui_texture(painter.ctx(), size) else {
        return;
    };
    let ppp = painter.pixels_per_point();
    let rect = egui::Rect::from_center_size(center, egui::Vec2::splat(size));
    let rect = egui::Rect::from_min_size(rect.min.round_to_pixels(ppp), rect.size());
    painter.image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::path::Path;

    use sha2::{Digest, Sha256};

    use super::*;

    const README: &str = include_str!("../assets/app-icon/README.md");

    /// `(sha256, file name)` pairs of the "SHA-256" list in the README.
    fn recorded() -> Vec<(&'static str, &'static str)> {
        README
            .lines()
            .filter_map(|l| {
                let (hash, name) = l.trim().split_once("  ")?;
                (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then_some((hash, name.trim()))
            })
            .collect()
    }

    #[test]
    fn delivered_files_match_the_recorded_sha256() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app-icon");
        let recorded = recorded();
        assert_eq!(
            recorded.len(),
            12,
            "README must list the 12 delivered files"
        );
        for (hash, name) in &recorded {
            let bytes = std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            let digest = Sha256::digest(&bytes);
            let mut hex = String::new();
            for b in digest {
                write!(hex, "{b:02x}").unwrap();
            }
            assert_eq!(&hex, hash, "{name} differs from the delivered file");
        }
        // Nothing else may sit in the folder unrecorded (README.md and .gitattributes excepted).
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "README.md" && n != ".gitattributes")
            .collect();
        on_disk.sort();
        let mut listed: Vec<String> = recorded.iter().map(|(_, n)| (*n).to_owned()).collect();
        listed.sort();
        assert_eq!(on_disk, listed);
    }

    #[test]
    fn window_icon_decodes_to_256_square_rgba() {
        let icon = window_icon().expect("embedded icon decodes");
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        // Transparent corners, opaque somewhere: it is the artwork, not a blank image.
        assert_eq!(icon.rgba[3], 0, "top-left pixel is transparent");
        assert!(icon.rgba.iter().skip(3).step_by(4).any(|a| *a == 255));
    }

    #[test]
    fn ui_png_is_the_smallest_that_is_not_upscaled() {
        // 24 logical px: 1x -> 24, 1.25x -> 30 -> 32, 1.5x -> 36 -> 48, 2x -> 48, 3x -> 72 -> 64.
        let edge = |ppp| UI_PNGS[ui_png_index(24.0, ppp)].0;
        assert_eq!(edge(1.0), 24);
        assert_eq!(edge(1.25), 32);
        assert_eq!(edge(1.5), 48);
        assert_eq!(edge(2.0), 48);
        assert_eq!(edge(3.0), 64);
    }

    #[test]
    fn ui_pngs_decode_to_their_edge_and_are_cached() {
        for (edge, bytes) in UI_PNGS {
            let icon = eframe::icon_data::from_png_bytes(bytes).expect("decodes");
            assert_eq!((icon.width, icon.height), (edge, edge));
        }
        let ctx = Context::default();
        let a = ui_texture(&ctx, 24.0).expect("texture");
        let b = ui_texture(&ctx, 24.0).expect("texture");
        assert_eq!(a.id(), b.id(), "second call reuses the cached texture");
    }
}
