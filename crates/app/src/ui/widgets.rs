use crate::theme;
use eframe::egui;

/// 白卡片上的浅灰输入框。默认 `TextEdit` 在纯白背景上没有边界，
/// 这里包一层浅灰底让它看得见。
pub fn field(
    ui: &mut egui::Ui,
    width: f32,
    value: &mut String,
    hint: &str,
    salt: &str,
    password: bool,
) -> egui::Response {
    let inner_w = (width - 22.0).max(60.0);
    let mut out = None;
    egui::Frame::new()
        .fill(theme::FIELD)
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(11, 7))
        .show(ui, |ui| {
            ui.set_width(inner_w);
            let edit = egui::TextEdit::singleline(value)
                .frame(egui::Frame::NONE)
                .password(password)
                .hint_text(hint)
                .id_salt(salt)
                .font(egui::TextStyle::Body)
                .desired_width(inner_w);
            out = Some(ui.add_sized([inner_w, 21.0], edit));
        });
    out.expect("输入框总会渲染")
}

pub fn caption(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(12.5).color(theme::TEXT2));
}

pub fn error_line(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(12.5).color(theme::DANGER));
}
