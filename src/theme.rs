//! Colours, fonts and the look: near-black, white dots, one red accent.

use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Rect, Stroke, StrokeKind, TextStyle,
    TextureHandle, TextureOptions, Ui, pos2, vec2,
};
use std::path::PathBuf;
use std::sync::Arc;

pub const CASE: Color32 = Color32::from_rgb(0x05, 0x05, 0x05);
pub const RAIL: Color32 = Color32::from_rgb(0x0C, 0x0C, 0x0C);
pub const WELL: Color32 = Color32::from_rgb(0x14, 0x14, 0x14);
pub const LINE: Color32 = Color32::from_rgb(0x24, 0x24, 0x24);
pub const EDGE: Color32 = Color32::from_rgb(0x4A, 0x4A, 0x4A);
pub const TEXT: Color32 = Color32::from_rgb(0xE4, 0xE4, 0xE4);
pub const MUTED: Color32 = Color32::from_rgb(0x8C, 0x8C, 0x8C);
pub const INK: Color32 = Color32::from_rgb(0x0A, 0x0A, 0x0A);
pub const RED: Color32 = Color32::from_rgb(0xD7, 0x19, 0x21);
pub const WARN: Color32 = Color32::from_rgb(0xF2, 0x6B, 0x63);

pub fn sans(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}
/// Dot-matrix display face. Too coarse to read below about 18 points.
pub fn dot(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("dot".into()))
}
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Nothing's own Ndot font can't be bundled. Use the user's copy if there is one.
fn find_ndot() -> Option<Vec<u8>> {
    let from_env = |k: &str, rest: &str| std::env::var_os(k).map(|p| PathBuf::from(p).join(rest));
    let folders = [
        Some(crate::config::dir().join("fonts")),
        from_env("LOCALAPPDATA", "Microsoft/Windows/Fonts"),
        from_env("WINDIR", "Fonts"),
    ];
    let mut found: Vec<PathBuf> = folders
        .into_iter()
        .flatten()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|d| d.flatten().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            name.starts_with("ndot") && [".ttf", ".otf", ".ttc"].iter().any(|e| name.ends_with(e))
        })
        .collect();
    // Prefer the regular weight over bold and italic files.
    found.sort_by_key(|p| {
        let n = p.to_string_lossy().to_lowercase();
        (n.contains("italic"), n.contains("bold"), n.len())
    });
    found.into_iter().filter_map(|p| std::fs::read(p).ok()).find(|b| {
        b.len() > 1000 && [&b"\0\x01\0\0"[..], b"OTTO", b"ttcf", b"true"].contains(&&b[..4])
    })
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    // Built without Switzer (see build.rs): egui's own font stands in for its heavier weights.
    #[cfg(not(switzer))]
    for name in ["medium", "bold"] {
        let chain = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(FontFamily::Name(name.into()), chain);
    }
    let mut add = |name: &str, data: FontData, family: FontFamily| {
        fonts.font_data.insert(name.into(), Arc::new(data));
        // Keep egui's own fonts as a fallback for symbols and emoji in sound names.
        let mut chain = vec![name.to_string()];
        chain.extend(FontDefinitions::default().families[&FontFamily::Proportional].iter().cloned());
        fonts.families.insert(family, chain);
    };
    #[cfg(switzer)]
    {
        add(
            "switzer",
            FontData::from_static(include_bytes!("../assets/Switzer-Regular.ttf")),
            FontFamily::Proportional,
        );
        add(
            "switzer-medium",
            FontData::from_static(include_bytes!("../assets/Switzer-Medium.ttf")),
            FontFamily::Name("medium".into()),
        );
        add(
            "switzer-bold",
            FontData::from_static(include_bytes!("../assets/Switzer-Semibold.ttf")),
            FontFamily::Name("bold".into()),
        );
    }
    add(
        "space-mono",
        FontData::from_static(include_bytes!("../assets/SpaceMono-Regular.ttf")),
        FontFamily::Monospace,
    );
    let display = match find_ndot() {
        Some(bytes) => FontData::from_owned(bytes),
        None => {
            let mut f = FontData::from_static(include_bytes!("../assets/Doto.ttf"));
            f.tweak.coords = VariationCoords::new([("wght", 800.0), ("ROND", 100.0)]);
            f
        }
    };
    add("dot", display, FontFamily::Name("dot".into()));
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Body, sans(14.0)),
            (TextStyle::Button, medium(14.0)),
            (TextStyle::Small, sans(12.5)),
            (TextStyle::Heading, dot(24.0)),
            (TextStyle::Monospace, mono(13.0)),
        ]
        .into();
        s.interaction.selectable_labels = false;
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 7.0);
        s.spacing.interact_size.y = 32.0;
        s.spacing.slider_rail_height = 2.0;
        s.spacing.combo_height = 320.0;

        let v = &mut s.visuals;
        v.override_text_color = None;
        v.panel_fill = CASE;
        v.window_fill = RAIL;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.window_corner_radius = CornerRadius::same(14);
        v.menu_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = WELL;
        v.selection.bg_fill = LINE;
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.hyperlink_color = TEXT;
        v.warn_fg_color = WARN;
        v.error_fg_color = WARN;
        v.weak_text_color = Some(MUTED);
        v.slider_trailing_fill = true;
        v.interact_cursor = Some(egui::CursorIcon::PointingHand);
        let w = &mut v.widgets;
        for (state, fill, line, text) in [
            (&mut w.noninteractive, RAIL, LINE, TEXT),
            (&mut w.inactive, WELL, LINE, TEXT),
            (&mut w.hovered, Color32::from_rgb(0x1C, 0x1C, 0x1C), EDGE, TEXT),
            (&mut w.active, Color32::from_rgb(0x26, 0x26, 0x26), MUTED, TEXT),
            (&mut w.open, Color32::from_rgb(0x1C, 0x1C, 0x1C), EDGE, TEXT),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, line);
            state.fg_stroke = Stroke::new(1.5, text);
            state.corner_radius = CornerRadius::same(8);
            state.expansion = 0.0;
        }
    });
}

/// Draw a sound's card and return its face. Each value eases from 0 to 1.
pub fn card(ui: &Ui, rect: Rect, hover: f32, press: f32, live: f32) -> Rect {
    let face = rect.shrink(press);
    let fill = RAIL.lerp_to_gamma(WELL, hover.max(live));
    let line = LINE.lerp_to_gamma(EDGE, hover * 0.6).lerp_to_gamma(MUTED, live);
    ui.painter().rect(face, 12, fill, Stroke::new(1.0, line), StrokeKind::Inside);
    face
}

/// One small repeating texture, so the dotted background costs a single rectangle to draw.
pub fn grid(ctx: &egui::Context) -> TextureHandle {
    const N: usize = 32;
    let mut rgba = vec![0u8; N * N * 4];
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            let cover = (2.2 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            rgba[(y * N + x) * 4..][..4].copy_from_slice(&[255, 255, 255, (cover * 255.0) as u8]);
        }
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([N, N], &rgba);
    ctx.load_texture("grid", image, TextureOptions::LINEAR_REPEAT)
}

pub fn paint_grid(ui: &Ui, grid: &TextureHandle) {
    let rect = ui.clip_rect();
    let uv = Rect::from_min_max(pos2(0.0, 0.0), (rect.size() / 16.0).to_pos2());
    ui.painter().image(grid.id(), rect, uv, Color32::from_white_alpha(14));
}

/// The window icon: a dotted waveform on black, with one red dot.
pub fn icon() -> egui::IconData {
    const N: i32 = 64;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            // A 5 x 5 board of dots, 10 pixels apart.
            let (col, row) = ((x - 7) / 10, (y - 7) / 10);
            let (dx, dy) = (x - (12 + col * 10), y - (12 + row * 10));
            let height = [0, 2, 1, 2, 0].get(col as usize).copied().unwrap_or(-1);
            let on = x >= 7 && y >= 7 && dx * dx + dy * dy <= 14 && (row - 2).abs() <= height;
            let (cx, cy) = ((14 - x).max(x - 49).max(0), (14 - y).max(y - 49).max(0));
            let c = if on && (col, row) == (4, 2) {
                RED
            } else if on {
                TEXT
            } else if cx * cx + cy * cy <= 196 {
                INK
            } else {
                Color32::TRANSPARENT
            };
            rgba.extend(c.to_array());
        }
    }
    egui::IconData { rgba, width: N as u32, height: N as u32 }
}
