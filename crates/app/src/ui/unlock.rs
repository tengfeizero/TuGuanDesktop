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
                ui.add_space(96.0);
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

                let wait = app.lockout_remaining();
                let ready = wait.is_none() && !app.busy;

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

                        let label = if app.busy {
                            "解锁中…"
                        } else if wait.is_some() {
                            "请稍候"
                        } else {
                            "解锁"
                        };
                        let clicked = ui
                            .add_enabled(
                                ready,
                                theme::primary_button(label).min_size(egui::vec2(300.0, 40.0)),
                            )
                            .clicked();
                        let enter = ready
                            && r.has_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if clicked || enter {
                            submit = true;
                        }

                        // 本机免密：默认关闭，勾选这件事本身就是在接受它的代价
                        if cfg!(windows) {
                            ui.add_space(12.0);
                            let mut remember = app.remember_me;
                            let resp = ui.checkbox(
                                &mut remember,
                                egui::RichText::new("在这台电脑上免密打开")
                                    .size(12.0)
                                    .color(theme::TEXT2),
                            );
                            if resp.changed() {
                                app.remember_me = remember;
                            }
                            if app.local_key && !app.remember_me {
                                ui.label(
                                    egui::RichText::new("解锁后将撤销本机凭据")
                                        .size(11.0)
                                        .color(theme::TEXT3),
                                );
                            }
                        }
                    });

                if let Some(err) = &app.auth_error {
                    ui.add_space(12.0);
                    widgets::error_line(ui, err);
                }
                if let Some(secs) = wait {
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(format!("输错次数过多，请 {secs} 秒后再试"))
                            .size(12.0)
                            .color(theme::DANGER),
                    );
                    // 倒计时得自己走，否则要等下一次输入才刷新
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(250));
                } else if app.fails >= 3 {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("已连续输错，请确认大小写与输入法状态")
                            .size(11.5)
                            .color(theme::TEXT3),
                    );
                }

                if app.local_key {
                    ui.add_space(14.0);
                    ui.label(
                        egui::RichText::new("本机免密已开启：取消勾选并解锁即可撤销")
                            .size(11.0)
                            .color(theme::TEXT3),
                    );
                }
            });

            if submit {
                app.submit_unlock();
            }
        });
}
