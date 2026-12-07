use crate::app::{App, Filter};
use crate::theme;
use crate::ui::widgets;
use eframe::egui;
use egui::{Color32, Pos2, Rect, RichText, Vec2};
use tg_core::{format_duration, MediaMeta};

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    top_bar(app, ui);
    filter_bar(app, ui);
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
                    egui::RichText::new(format!("{} 个", app.metas.len()))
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
                        .add_sized([84.0, 32.0], theme::ghost_button("改密码"))
                        .clicked()
                    {
                        app.open_password_dialog();
                    }
                    ui.add_space(8.0);
                    if ui
                        .add_sized([100.0, 32.0], theme::primary_button("导入"))
                        .clicked()
                    {
                        app.pick_and_import();
                    }
                });
            });
        });
}

/// 四段筛选：全部 / 图片 / 视频 / 音频。数字跟着当前库实时算。
fn filter_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::top("gallery-filter")
        .exact_size(44.0)
        .frame(
            egui::Frame::new()
                .fill(theme::CARD)
                .inner_margin(egui::Margin::symmetric(18, 0)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                for f in Filter::ALL {
                    let count = app.metas.iter().filter(|m| f.accepts(m.kind)).count();
                    if segment(ui, f == app.filter, &format!("{} {}", f.label(), count)) {
                        app.filter = f;
                    }
                    ui.add_space(18.0);
                }
            });
        });
}

/// 一段筛选：文字 + 选中时下方一条绿线，和移动端一致。
fn segment(ui: &mut egui::Ui, selected: bool, text: &str) -> bool {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(13.5),
        if selected { theme::TEXT } else { theme::TEXT2 },
    );
    let w = galley.size().x.max(24.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 44.0), egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let painter = ui.painter_at(rect);
    painter.galley(
        Pos2::new(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5 - 2.0),
        galley,
        Color32::PLACEHOLDER,
    );
    if selected {
        let bar = Rect::from_min_size(
            Pos2::new(rect.center().x - 9.0, rect.bottom() - 9.0),
            Vec2::new(18.0, 2.5),
        );
        painter.rect_filled(bar, egui::CornerRadius::same(1), theme::GREEN);
    }
    resp.clicked()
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
            let shown: Vec<MediaMeta> = app
                .metas
                .iter()
                .filter(|m| app.filter.accepts(m.kind))
                .cloned()
                .collect();
            if shown.is_empty() {
                empty_state(app, ui, app.metas.is_empty());
                return;
            }
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let gap = 16.0;
                    let card_w = 172.0;
                    let cols =
                        (((ui.available_width() + gap) / (card_w + gap)).floor() as usize).max(1);
                    let count = shown.len();
                    let mut start = 0;
                    while start < count {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            // 切片迭代，顺手省掉每张卡片一次 clone
                            for meta in &shown[start..(start + cols).min(count)] {
                                card(app, ui, meta, card_w);
                            }
                        });
                        ui.add_space(gap + 6.0);
                        start += cols;
                    }
                });
        });
}

fn card(app: &mut App, ui: &mut egui::Ui, meta: &MediaMeta, w: f32) {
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
            // 音频常常没有内嵌封面：别写成「读取中」，那会一直转下去
            app.request_thumb(&meta.id);
            let (glyph, font) = if meta.kind.is_audio() {
                ("♪", 34.0)
            } else {
                ("读取中", 11.5)
            };
            painter.text(
                img_rect.center(),
                egui::Align2::CENTER_CENTER,
                glyph,
                egui::FontId::proportional(font),
                theme::TEXT3,
            );
        }
    }

    // 音视频右下角挂个时长，扫一眼就知道多长
    if meta.duration_ms > 0 {
        let label = format_duration(meta.duration_ms);
        let galley = painter.layout_no_wrap(
            label,
            egui::FontId::proportional(11.0),
            Color32::WHITE,
        );
        let pad = Vec2::new(9.0, 3.0);
        let pill = Rect::from_min_size(
            Pos2::new(
                img_rect.right() - galley.size().x - pad.x * 2.0 - 6.0,
                img_rect.bottom() - galley.size().y - pad.y * 2.0 - 6.0,
            ),
            galley.size() + pad * 2.0,
        );
        painter.rect_filled(
            pill,
            egui::CornerRadius::same(4),
            Color32::from_black_alpha(150),
        );
        painter.galley(pill.min + pad, galley, Color32::WHITE);
    }

    // 视频卡片左上角一个小三角，和移动端的播放标记对齐
    if meta.kind.is_video() {
        let c = Pos2::new(img_rect.left() + 14.0, img_rect.top() + 14.0);
        let tri = vec![
            Pos2::new(c.x, c.y - 6.0),
            Pos2::new(c.x, c.y + 6.0),
            Pos2::new(c.x + 10.0, c.y),
        ];
        painter.add(egui::Shape::convex_polygon(
            tri,
            Color32::from_white_alpha(220),
            egui::Stroke::NONE,
        ));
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
        app.open_player(meta);
    }

    let meta_for_menu = meta.clone();
    resp.context_menu(|ui| {
        if ui.button("打开").clicked() {
            app.open_player(&meta_for_menu);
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

fn empty_state(app: &mut App, ui: &mut egui::Ui, library_empty: bool) {
    ui.vertical_centered(|ui| {
        ui.add_space(120.0);
        let (title, hint) = if library_empty {
            ("还没有内容", "可以导入图片、音频和视频")
        } else {
            ("这一类里还没有东西", "换个筛选看看，或者导入一些")
        };
        ui.label(egui::RichText::new(title).size(15.0).color(theme::TEXT2));
        ui.add_space(5.0);
        ui.label(egui::RichText::new(hint).size(12.0).color(theme::TEXT3));
        ui.add_space(20.0);
        if ui
            .add_sized([132.0, 36.0], theme::primary_button("导入"))
            .clicked()
        {
            app.pick_and_import();
        }
    });
}

fn dialogs(app: &mut App, ctx: &egui::Context) {
    rename_dialog(app, ctx);
    delete_dialog(app, ctx);
    change_password_dialog(app, ctx);
}

/// 修改主密码：验证旧密码 → 新 salt 派生 KEK → 只重新包裹 DEK。
/// 图库文件一个字节都不动，所以再大的图库也是秒级。
fn change_password_dialog(app: &mut App, ctx: &egui::Context) {
    if app.changing_pw.is_none() {
        return;
    }
    let mut close = false;
    let mut submit = false;

    egui::Window::new("修改主密码")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_width(320.0);
            let dlg = app.changing_pw.as_mut().expect("上面判过存在");

            ui.label(
                egui::RichText::new("只重新包裹数据密钥，图库文件不动。本机免密凭据不受影响。")
                    .size(12.0)
                    .color(theme::TEXT2),
            );
            ui.add_space(12.0);

            widgets::caption(ui, "当前主密码");
            let r0 = widgets::field(ui, 320.0, &mut dlg.old, "现在的主密码", "pw-old", true);
            ui.add_space(10.0);
            widgets::caption(ui, "新密码");
            let r1 = widgets::field(
                ui,
                320.0,
                &mut dlg.new1,
                &format!("至少 {} 位，建议 12 位以上", tg_core::MIN_PASSWORD_LEN),
                "pw-new1",
                true,
            );
            ui.add_space(10.0);
            widgets::caption(ui, "再输一次新密码");
            let r2 = widgets::field(ui, 320.0, &mut dlg.new2, "确认新密码", "pw-new2", true);

            if let Some(err) = &dlg.error {
                ui.add_space(8.0);
                widgets::error_line(ui, err);
            }

            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter))
                && (r0.has_focus() || r1.has_focus() || r2.has_focus());

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!dlg.busy, theme::ghost_button("取消"))
                    .clicked()
                {
                    close = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if dlg.busy { "正在修改…" } else { "修改" };
                    if ui
                        .add_enabled(!dlg.busy, theme::primary_button(label))
                        .clicked()
                    {
                        submit = true;
                    }
                });
            });

            if enter && !dlg.busy {
                submit = true;
            }
        });

    if close {
        let busy = app.changing_pw.as_ref().is_some_and(|d| d.busy);
        if !busy {
            if let Some(dlg) = &mut app.changing_pw {
                dlg.clear();
            }
            app.changing_pw = None;
        }
    } else if submit {
        app.submit_change_password();
    }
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
