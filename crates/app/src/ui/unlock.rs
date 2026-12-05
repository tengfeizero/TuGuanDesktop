use crate::app::App;
use crate::theme;
use crate::ui::widgets;
use eframe::egui;

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(theme::BG))
        .show(ui, |ui| {
            let mut submit = false;

            ui.vertical_centered(|ui| {
                ui.add_space(110.0);
                ui.label(
                    egui::RichText::new("图管已锁定")
                        .size(22.0)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.add_space(5.0);
                ui.label(
                    egui::RichText::new("输入主密码解锁")
                        .size(13.0)
                        .color(theme::TEXT2),
                );
                ui.add_space(24.0);

                egui::Frame::new()
                    .fill(theme::CARD)
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(20))
                    .show(ui, |ui| {
                        ui.set_width(300.0);
                        let r = widgets::field(ui, 300.0, &mut app.pw, "主密码", "unlock-pw", true);
                        if app.focus_pw {
                            r.request_focus();
                            app.focus_pw = false;
                        }
                        // 一旦重新输入，就把上一次的错误提示收掉，避免看起来像刚输错
                        if r.changed() {
                            app.auth_error = None;
                        }
                        ui.add_space(14.0);

                        let label = if app.busy { "解锁中…" } else { "解锁" };
                        let clicked = ui
                            .add_enabled(
                                !app.busy,
                                theme::primary_button(label).min_size(egui::vec2(300.0, 40.0)),
                            )
                            .clicked();
                        let enter = r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if (clicked || enter) && !app.busy {
                            submit = true;
                        }
                    });

                if let Some(err) = &app.auth_error {
                    ui.add_space(12.0);
                    widgets::error_line(ui, err);
                }
                if app.fails >= 3 {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("已连续输错，请确认大小写与输入法状态")
                            .size(11.5)
                            .color(theme::TEXT3),
                    );
                }
            });

            if submit {
                app.submit_unlock();
            }
        });
}
