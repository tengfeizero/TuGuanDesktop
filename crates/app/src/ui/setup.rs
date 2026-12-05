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
                ui.add_space(76.0);
                ui.label(
                    egui::RichText::new("图管")
                        .size(27.0)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.add_space(5.0);
                ui.label(
                    egui::RichText::new("为私密相册设一把钥匙")
                        .size(13.5)
                        .color(theme::TEXT2),
                );
                ui.add_space(26.0);

                egui::Frame::new()
                    .fill(theme::CARD)
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(24))
                    .show(ui, |ui| {
                        ui.set_width(330.0);

                        widgets::caption(ui, "主密码");
                        let r1 = widgets::field(
                            ui,
                            330.0,
                            &mut app.pw1,
                            "至少 8 位，建议 12 位以上",
                            "setup-pw1",
                            true,
                        );
                        ui.add_space(13.0);
                        widgets::caption(ui, "再输一次");
                        let r2 = widgets::field(
                            ui,
                            330.0,
                            &mut app.pw2,
                            "确认主密码",
                            "setup-pw2",
                            true,
                        );
                        if app.focus_pw {
                            r1.request_focus();
                            app.focus_pw = false;
                        }

                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter))
                            && (r1.has_focus() || r2.has_focus());

                        ui.add_space(20.0);
                        let label = if app.busy {
                            "正在建立密钥库…"
                        } else {
                            "创建图库"
                        };
                        let clicked = ui
                            .add_enabled(
                                !app.busy,
                                theme::primary_button(label).min_size(egui::vec2(330.0, 40.0)),
                            )
                            .clicked();
                        if (clicked || enter) && !app.busy {
                            submit = true;
                        }
                    });

                if let Some(err) = &app.auth_error {
                    ui.add_space(12.0);
                    widgets::error_line(ui, err);
                }

                ui.add_space(22.0);
                ui.label(
                    egui::RichText::new("主密码不会被保存，也不会上传。")
                        .size(12.0)
                        .color(theme::TEXT3),
                );
                ui.label(
                    egui::RichText::new("忘记它，图片将永久无法恢复。")
                        .size(12.0)
                        .color(theme::TEXT3),
                );
            });

            if submit {
                submit_form(app);
            }
        });
}

fn submit_form(app: &mut App) {
    let pw1 = app.pw1.clone();
    let pw2 = app.pw2.clone();
    if pw1.chars().count() < 8 {
        app.auth_error = Some("主密码至少 8 位".into());
        return;
    }
    if pw1 != pw2 {
        app.auth_error = Some("两次输入不一致".into());
        return;
    }
    app.submit_create(pw1);
}
