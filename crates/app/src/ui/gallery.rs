use crate::app::App;
use crate::theme;
use eframe::egui;
use egui::{Color32, Pos2, Rect, RichText, Vec2};
use tg_core::ImageMeta;

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    top_bar(app, ui);
    progress_panel(app, ui);
    central(app, ui);
    dialogs(app, &ctx);
}

fn top_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::top("gallery-top")
        .exact_size(56.0)
        .frame(
            egui::Frame::new()
                .fill(theme::CARD)
                .inner_margin(egui::Margin::symmetric(18, 0)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(
                    egui::RichText::new("图管")
                        .size(16.5)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(format!("{} 张", app.metas.len()))
                        .size(12.5)
                        .color(theme::TEXT2),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_sized([84.0, 32.0], theme::ghost_button("锁定"))
                        .clicked()
                    {
                        app.lock_now(None);
                    }
                    ui.add_space(8.0);
                    if ui
                        .add_sized([100.0, 32.0], theme::primary_button("导入图片"))
                        .clicked()
                    {
                        app.pick_and_import();
                    }
                });
            });
        });
}

fn progress_panel(app: &mut App, ui: &mut egui::Ui) {
    let Some((done, total)) = app.import_progress else {
        return;
    };
    egui::Panel::bottom("import-progress")
        .frame(
            egui::Frame::new()
                .fill(theme::CARD)
                .inner_margin(egui::Margin::symmetric(18, 10)),
        )
        .show(ui, |ui| {
            let frac = if total == 0 {
                0.0
            } else {
                done as f32 / total as f32
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_height(6.0)
                    .text(format!("正在导入 {done} / {total}")),
            );
        });
}

fn central(app: &mut App, ui: &mut egui::Ui) {
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::BG)
                .inner_margin(egui::Margin::symmetric(18, 16)),
        )
        .show(ui, |ui| {
            if app.metas.is_empty() {
                empty_state(app, ui);
                return;
            }
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let gap = 16.0;
                    let card_w = 172.0;
                    let cols =
                        (((ui.available_width() + gap) / (card_w + gap)).floor() as usize).max(1);
                    let count = app.metas.len();
                    let mut start = 0;
                    while start < count {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for i in start..(start + cols).min(count) {
                                let meta = app.metas[i].clone();
                                card(app, ui, &meta, card_w);
                            }
                        });
                        ui.add_space(gap + 6.0);
                        start += cols;
                    }
                });
        });
}

fn card(app: &mut App, ui: &mut egui::Ui, meta: &ImageMeta, w: f32) {
    let thumb_h = (w * 0.78).round();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, thumb_h + 44.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    let img_rect = Rect::from_min_size(rect.min, Vec2::new(w, thumb_h));

    painter.rect_filled(
        img_rect,
        egui::CornerRadius::ZERO,
        Color32::from_rgb(0xE2, 0xE2, 0xE2),
    );

    match app.thumbs.get(&meta.id) {
        Some(tex) => {
            let uv = cover_uv(tex.resolution_vec2(), img_rect.size());
            painter.image(tex.id(), img_rect, uv, Color32::WHITE);
        }
        None => {
            app.request_thumb(&meta.id);
            painter.text(
                img_rect.center(),
                egui::Align2::CENTER_CENTER,
                "读取中",
                egui::FontId::proportional(11.5),
                theme::TEXT3,
            );
        }
    }

    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let name_rect = Rect::from_min_size(
        Pos2::new(rect.left(), img_rect.bottom() + 7.0),
        Vec2::new(w, 19.0),
    );
    ui.put(
        name_rect,
        egui::Label::new(RichText::new(&meta.name).size(13.0).color(theme::TEXT))
            .truncate()
            .selectable(false),
    );
    let sub_rect = Rect::from_min_size(
        Pos2::new(rect.left(), name_rect.bottom() + 1.0),
        Vec2::new(w, 15.0),
    );
    ui.put(
        sub_rect,
        egui::Label::new(RichText::new(meta.subtitle()).size(11.5).color(theme::TEXT3))
            .truncate()
            .selectable(false),
    );

    if resp.clicked() {
        app.open_viewer(meta);
    }

    let meta_for_menu = meta.clone();
    resp.context_menu(|ui| {
        if ui.button("查看").clicked() {
            app.open_viewer(&meta_for_menu);
            ui.close();
        }
        if ui.button("重命名").clicked() {
            app.renaming = Some((meta_for_menu.id.clone(), meta_for_menu.name.clone()));
            ui.close();
        }
        if ui.button("导出到…").clicked() {
            app.export_image(meta_for_menu.id.clone(), meta_for_menu.name.clone());
            ui.close();
        }
        ui.separator();
        if ui
            .button(egui::RichText::new("删除").color(theme::DANGER))
            .clicked()
        {
            app.deleting = Some(meta_for_menu.clone());
            ui.close();
        }
    });
}

fn empty_state(app: &mut App, ui: &mut egui::Ui) {
    ui.vertical_centered(|ui| {
        ui.add_space(120.0);
        ui.label(
            egui::RichText::new("还没有图片")
                .size(15.0)
                .color(theme::TEXT2),
        );
        ui.add_space(5.0);
        ui.label(
            egui::RichText::new("导入后原文件会被删除，只留下加密副本")
                .size(12.0)
                .color(theme::TEXT3),
        );
        ui.add_space(20.0);
        if ui
            .add_sized([132.0, 36.0], theme::primary_button("导入图片"))
            .clicked()
        {
            app.pick_and_import();
        }
    });
}

fn dialogs(app: &mut App, ctx: &egui::Context) {
    rename_dialog(app, ctx);
    delete_dialog(app, ctx);
}

fn rename_dialog(app: &mut App, ctx: &egui::Context) {
    let Some((id, current)) = app.renaming.clone() else {
        return;
    };
    let mut name = current;
    let mut close = false;
    let mut commit = false;

    egui::Window::new("重命名")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_width(300.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut name)
                    .desired_width(300.0)
                    .hint_text("图片名称"),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                commit = true;
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.add(theme::ghost_button("取消")).clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(theme::primary_button("保存")).clicked() {
                        commit = true;
                    }
                });
            });
        });

    if commit {
        let trimmed = name.trim().to_owned();
        if trimmed.is_empty() {
            app.notify("名称不能为空");
        } else {
            app.rename_image(id, trimmed);
            app.renaming = None;
        }
    } else if close {
        app.renaming = None;
    }
}

fn delete_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(meta) = app.deleting.clone() else {
        return;
    };
    let mut close = false;
    let mut confirm = false;

    egui::Window::new("删除图片")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_width(300.0);
            ui.label(
                egui::RichText::new(format!("「{}」", meta.name))
                    .size(14.0)
                    .color(theme::TEXT),
            );
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("删除后无法恢复。")
                    .size(12.5)
                    .color(theme::TEXT2),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui.add(theme::ghost_button("取消")).clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn = egui::Button::new(
                        egui::RichText::new("删除")
                            .color(Color32::WHITE)
                            .size(14.5),
                    )
                    .fill(theme::DANGER)
                    .corner_radius(egui::CornerRadius::same(8));
                    if ui.add(btn).clicked() {
                        confirm = true;
                    }
                });
            });
        });

    if confirm {
        app.delete_image(meta.id);
        app.deleting = None;
    } else if close {
        app.deleting = None;
    }
}

/// 缩略图按「填满卡片」裁切，不变形。
fn cover_uv(tex: Vec2, target: Vec2) -> Rect {
    if tex.x <= 0.0 || tex.y <= 0.0 || target.x <= 0.0 || target.y <= 0.0 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    let tr = tex.x / tex.y;
    let dr = target.x / target.y;
    if tr > dr {
        let w = dr / tr;
        let x0 = (1.0 - w) * 0.5;
        Rect::from_min_max(Pos2::new(x0, 0.0), Pos2::new(x0 + w, 1.0))
    } else {
        let h = tr / dr;
        let y0 = (1.0 - h) * 0.5;
        Rect::from_min_max(Pos2::new(0.0, y0), Pos2::new(1.0, y0 + h))
    }
}
