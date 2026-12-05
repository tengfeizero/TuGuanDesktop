//! 视觉：颜色、字号、中文字体。
//!
//! 桌面端延续手机端的克制风格 —— 灰底、白卡片、单一强调色。
//! 字体用系统自带的中文字库，不往安装包里塞几 MB 字体。

use egui::{Color32, FontFamily, FontId, TextStyle};

pub const BG: Color32 = Color32::from_rgb(0xED, 0xED, 0xED);
pub const CARD: Color32 = Color32::WHITE;
pub const TEXT: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1A);
pub const TEXT2: Color32 = Color32::from_rgb(0x88, 0x88, 0x88);
pub const TEXT3: Color32 = Color32::from_rgb(0xB2, 0xB2, 0xB2);
pub const GREEN: Color32 = Color32::from_rgb(0x07, 0xC1, 0x60);
pub const GREEN_DARK: Color32 = Color32::from_rgb(0x06, 0xAE, 0x56);
pub const LINE: Color32 = Color32::from_rgb(0xE5, 0xE5, 0xE5);
pub const FIELD: Color32 = Color32::from_rgb(0xF7, 0xF7, 0xF7);
pub const DANGER: Color32 = Color32::from_rgb(0xE6, 0x43, 0x40);

/// 系统字体候选，按优先级尝试。中文字形缺失时界面会变成一片方框，
/// 所以宁可多试几个路径。
const FONT_CANDIDATES: &[&str] = &[
    "C:/Windows/Fonts/simhei.ttf",
    "C:/Windows/Fonts/msyh.ttc",
    "C:/Windows/Fonts/msyh.ttf",
    "C:/Windows/Fonts/simsun.ttc",
    "C:/Windows/Fonts/Deng.ttf",
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    install_style(ctx);
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded = None;

    for path in FONT_CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(bytes).into());
            loaded = Some(*path);
            break;
        }
    }

    if loaded.is_some() {
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "cjk".to_owned());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .push("cjk".to_owned());
    }
    ctx.set_fonts(fonts);
    if loaded.is_none() {
        log::warn!("没有找到可用的中文字体，界面上的汉字可能显示为方框");
    }
}

fn install_style(ctx: &egui::Context) {
    ctx.style_mut(|style| {
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(19.0, FontFamily::Proportional),
        );
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(14.5, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.5, FontFamily::Proportional),
        );
        style
            .text_styles
            .insert(TextStyle::Small, FontId::new(12.0, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        );

        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.menu_margin = egui::Margin::same(6);

        let mut v = egui::Visuals::light();
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = BG;
        v.override_text_color = Some(TEXT);
        v.hyperlink_color = GREEN;
        v.selection.bg_fill = GREEN.gamma_multiply(0.35);
        v.selection.stroke = egui::Stroke::new(1.0, GREEN);
        v.widgets.noninteractive.bg_fill = CARD;
        v.widgets.inactive.bg_fill = CARD;
        v.widgets.inactive.weak_bg_fill = CARD;
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0xF2, 0xF2, 0xF2);
        v.widgets.active.weak_bg_fill = Color32::from_rgb(0xE8, 0xE8, 0xE8);
        v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT);
        v.window_stroke = egui::Stroke::new(1.0, LINE);
        style.visuals = v;
    });
}

/// 主按钮：绿底白字，圆角 8，固定高度。
pub fn primary_button(text: &str) -> egui::Button<'static> {
    let text = text.to_owned();
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).size(15.0))
        .fill(GREEN)
        .corner_radius(egui::CornerRadius::same(8))
}

pub fn ghost_button(text: &str) -> egui::Button<'static> {
    let text = text.to_owned();
    egui::Button::new(egui::RichText::new(text).color(TEXT).size(14.0))
        .fill(CARD)
        .corner_radius(egui::CornerRadius::same(8))
        .stroke(egui::Stroke::new(1.0, LINE))
}
