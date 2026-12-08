//! 播放页：铺满整窗的黑色页面，视频画面 / 音频封面居中，底部进度与上下一首。
//!
//! 只有一条隐私规则：**离开这一页就停**。切后台、锁定、收托盘、点关闭都会把
//! 播放器丢掉，`Sink` 一 drop 声音立刻停，解密读取器与 DEK 副本一起清零。

use crate::app::App;
use crate::media::audio::AudioPlayer;
use crate::media::video::{VideoEvent, VideoFrame, VideoPlayer};
use crate::theme;
use eframe::egui;
use egui::{Color32, Pos2, Rect, Sense, Vec2};
use std::collections::VecDeque;
use std::time::Duration;
use tg_core::{format_duration, MediaMeta};

pub struct Player {
    pub meta: MediaMeta,
    /// 音频文件用这个
    pub audio: Option<AudioPlayer>,
    /// 视频文件用这个（画面与音轨都在里面）
    pub video: Option<VideoPlayer>,
    /// 音轨解不出来时的说明，界面要如实说
    pub silent_hint: Option<String>,
    pub error: Option<String>,
    /// 拖动进度条时的本地比例，松手才真正 seek
    drag: Option<f32>,
    /// 解码出来还没上屏的帧。留几帧用来对齐播放头。
    pending: VecDeque<VideoFrame>,
    /// 当前画面纹理，复用同一个句柄，避免每帧新建
    texture: Option<egui::TextureHandle>,
}

impl Player {
    pub fn new(meta: &MediaMeta) -> Self {
        Self {
            meta: meta.clone(),
            audio: None,
            video: None,
            silent_hint: None,
            error: None,
            drag: None,
            pending: VecDeque::with_capacity(8),
            texture: None,
        }
    }

    fn is_playing(&self) -> bool {
        if let Some(v) = &self.video {
            v.is_playing()
        } else if let Some(a) = &self.audio {
            a.is_playing()
        } else {
            false
        }
    }

    fn position_ms(&self) -> u64 {
        if let Some(v) = &self.video {
            v.position_ms()
        } else if let Some(a) = &self.audio {
            a.position_ms()
        } else {
            0
        }
    }

    fn duration_ms(&self) -> u64 {
        if let Some(v) = &self.video {
            v.duration_ms
        } else if let Some(a) = &self.audio {
            a.duration_ms()
        } else {
            self.meta.duration_ms
        }
    }

    fn toggle(&mut self) {
        if let Some(v) = &mut self.video {
            v.toggle();
        } else if let Some(a) = &self.audio {
            a.toggle();
        }
    }

    fn seek_to(&mut self, ms: u64) {
        if let Some(v) = &mut self.video {
            v.seek_to(ms);
            // 旧位置的帧已经没用了，丢掉，否则会闪回一下
            self.pending.clear();
        } else if let Some(a) = &self.audio {
            a.seek_to(ms);
        }
    }

    fn finished(&self) -> bool {
        if let Some(v) = &self.video {
            v.eos
        } else if let Some(a) = &self.audio {
            a.finished()
        } else {
            false
        }
    }

    /// 收帧、挑一帧该显示的、传成纹理。
    ///
    /// 解码线程可能跑在播放头前面（队列里是未来几帧），也可能落后。这里的规则
    /// 是「丢掉过期的、取最新且已经到点的」——落后时直接跳帧，不会越播越晚。
    ///
    /// 前面跑得快时不能把未来的帧从队头挤掉：解码远快于播放的话，一挤就只剩
    /// 末尾几帧，播放头还在开头，画面会一直冻住而声音照走。收到上限就不再取，
    /// 让解码线程在通道上等着（背压）。
    fn pump_video(&mut self, ctx: &egui::Context) {
        let Some(v) = self.video.as_mut() else { return };
        // 8 帧 ≈ 250ms 余量；通道里还有 4 格，加起来足够平滑
        while self.pending.len() < 8 {
            match v.rx.try_recv() {
                Ok(VideoEvent::Frame(f)) => self.pending.push_back(f),
                Ok(VideoEvent::Eos) => v.eos = true,
                Ok(VideoEvent::Error(e)) => self.error = Some(e),
                Err(_) => break,
            }
        }

        let pos = v.position_ms();
        let paused = !v.is_playing();
        // 暂停时不要把缓冲清空，否则暂停瞬间画面会闪
        if !paused {
            while let Some(f) = self.pending.front() {
                if f.pts_ms + 80 < pos {
                    self.pending.pop_front();
                } else {
                    break;
                }
            }
        }

        // 已经到点的帧全部取走，只把最后一帧传纹理——中间那些本来就看不见。
        // 直接 pop 出来，不 clone：一帧 960×540 有 2 MB，clone 纯属浪费。
        let mut due = None;
        while let Some(f) = self.pending.front() {
            if f.pts_ms <= pos.saturating_add(60) {
                due = self.pending.pop_front();
            } else {
                break;
            }
        }
        let Some(frame) = due else { return };
        self.upload(ctx, frame);
    }

    fn upload(&mut self, ctx: &egui::Context, frame: VideoFrame) {
        if frame.width == 0 || frame.height == 0 || frame.rgba.is_empty() {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        match &mut self.texture {
            Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
            None => {
                self.texture = Some(ctx.load_texture(
                    format!("frame:{}", self.meta.id),
                    image,
                    egui::TextureOptions::LINEAR,
                ))
            }
        }
    }
}

enum Action {
    None,
    Close,
    Prev,
    Next,
    Toggle,
    Seek(u64),
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let Some(mut player) = app.player.take() else {
        return;
    };
    let ctx = ui.ctx().clone();
    let mut action = Action::None;

    // 视频：先把解码线程推来的帧收掉
    player.pump_video(&ctx);

    // 封面：音频的内嵌封面存在 thumbs 里，和图片缩略图同一条通路
    let cover = app.thumbs.get(&player.meta.id).cloned();
    if cover.is_none() && player.meta.kind.is_audio() && player.audio.is_some() {
        app.request_thumb(&player.meta.id);
    }

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        action = Action::Close;
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
        action = Action::Toggle;
    }

    let (pos, dur, playing) = (player.position_ms(), player.duration_ms(), player.is_playing());
    let texture = player.texture.clone();

    egui::CentralPanel::no_frame()
        .frame(
            egui::Frame::new()
                .fill(Color32::BLACK)
                .inner_margin(egui::Margin::same(0)),
        )
        .show(ui, |ui| {
            let rect = ui.available_rect_before_wrap();
            // 点画面任意处切换控件显示的时机不多，这里只做「点一下播放/暂停」
            let resp = ui.allocate_rect(rect, Sense::click());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, egui::CornerRadius::ZERO, Color32::BLACK);

            if resp.clicked() {
                action = Action::Toggle;
            }

            // —— 画面区：扣除底部控制条的高度 ——
            let content = Rect::from_min_max(
                rect.min,
                Pos2::new(rect.right(), rect.bottom() - 150.0),
            );

            match &texture {
                Some(tex) => {
                    let size = tex.resolution_vec2();
                    let scale = (content.width() / size.x)
                        .min(content.height() / size.y)
                        .min(1.0);
                    let dst = Rect::from_center_size(content.center(), size * scale);
                    painter.image(
                        tex.id(),
                        dst,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                None if player.video.is_some() => {
                    // 还没出第一帧
                    painter.text(
                        content.center(),
                        egui::Align2::CENTER_CENTER,
                        if player.error.is_some() {
                            "无法播放"
                        } else {
                            "正在解码…"
                        },
                        egui::FontId::proportional(14.0),
                        Color32::from_gray(120),
                    );
                }
                None => {
                    // 音频：封面居中，没有就画个音符
                    let side = (content.width() * 0.38)
                        .min(content.height() * 0.72)
                        .clamp(120.0, 320.0);
                    let cover_rect =
                        Rect::from_center_size(content.center(), Vec2::splat(side));
                    match &cover {
                        Some(tex) => {
                            painter.image(
                                tex.id(),
                                cover_rect,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }
                        None => music_placeholder(&painter, cover_rect),
                    }
                }
            }

            // —— 顶部：名字 + 关闭 ——
            painter.text(
                Pos2::new(rect.left() + 20.0, rect.top() + 22.0),
                egui::Align2::LEFT_CENTER,
                &player.meta.name,
                egui::FontId::proportional(13.5),
                Color32::from_gray(235),
            );
            let close_rect = Rect::from_min_size(
                Pos2::new(rect.right() - 84.0, rect.top() + 12.0),
                Vec2::new(62.0, 28.0),
            );
            let btn = egui::Button::new(
                egui::RichText::new("关闭")
                    .size(13.0)
                    .color(Color32::from_gray(230)),
            )
            .fill(Color32::from_black_alpha(120))
            .corner_radius(egui::CornerRadius::same(7));
            if ui.put(close_rect, btn).clicked() {
                action = Action::Close;
            }

            // —— 底部：提示、时间、进度、按钮 ——
            let bottom = rect.bottom() - 22.0;
            if let Some(hint) = player.silent_hint.as_ref().filter(|_| player.error.is_none()) {
                painter.text(
                    Pos2::new(rect.center().x, bottom - 134.0),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    egui::FontId::proportional(11.5),
                    Color32::from_rgb(0xD9, 0xA0, 0x2B),
                );
            }

            let bar_rect = Rect::from_min_max(
                Pos2::new(rect.left() + 90.0, bottom - 104.0),
                Pos2::new(rect.right() - 90.0, bottom - 80.0),
            );
            if let Some(target) = progress_bar(ui, bar_rect, pos, dur, &mut player.drag) {
                action = Action::Seek(target);
            }

            let time_text = match &player.error {
                Some(err) => err.clone(),
                None => format!("{} / {}", format_duration(pos), format_duration(dur)),
            };
            painter.text(
                Pos2::new(rect.center().x, bottom - 60.0),
                egui::Align2::CENTER_CENTER,
                time_text,
                egui::FontId::proportional(12.5),
                if player.error.is_some() {
                    theme::DANGER
                } else {
                    Color32::from_gray(170)
                },
            );

            let mid_y = bottom - 24.0;
            let prev_rect =
                Rect::from_center_size(Pos2::new(rect.center().x - 110.0, mid_y), Vec2::new(86.0, 34.0));
            let play_rect =
                Rect::from_center_size(Pos2::new(rect.center().x, mid_y), Vec2::new(104.0, 34.0));
            let next_rect =
                Rect::from_center_size(Pos2::new(rect.center().x + 110.0, mid_y), Vec2::new(86.0, 34.0));

            if ui.put(prev_rect, dark_button("上一个")).clicked() {
                action = Action::Prev;
            }
            let label = if playing { "暂停" } else { "播放" };
            let play_btn = egui::Button::new(
                egui::RichText::new(label).color(Color32::WHITE).size(14.5),
            )
            .fill(theme::GREEN)
            .corner_radius(egui::CornerRadius::same(8));
            if ui.put(play_rect, play_btn).clicked() {
                action = Action::Toggle;
            }
            if ui.put(next_rect, dark_button("下一个")).clicked() {
                action = Action::Next;
            }

            // 视频顺手报一下分辨率：MF 会缩到 960×540 内，这里显示的是缩放后的实际值，
            // 用户看得出「我原片是 1080p，这里是缩过的」。
            let hint = match player.video.as_ref() {
                Some(v) if v.width > 0 => format!(
                    "{}×{} · Esc 退出 · 切到后台或锁屏会自动停止",
                    v.width, v.height
                ),
                _ => "Esc 退出 · 切到后台或锁屏会自动停止".to_owned(),
            };
            painter.text(
                Pos2::new(rect.center().x, bottom + 2.0),
                egui::Align2::CENTER_BOTTOM,
                hint,
                egui::FontId::proportional(11.5),
                Color32::from_gray(120),
            );

            if playing {
                // 视频要按帧率刷；音频 120ms 更新一次进度就够
                let interval = if player.video.is_some() { 16 } else { 120 };
                ctx.request_repaint_after(Duration::from_millis(interval));
            }
        });

    // 播完自动下一条。列表末尾就停住，不循环。
    if matches!(action, Action::None) && player.finished() {
        action = Action::Next;
    }

    app.player = Some(player);

    match action {
        Action::None => {}
        Action::Close => app.player = None,
        Action::Toggle => {
            if let Some(p) = app.player.as_mut() {
                p.toggle();
            }
        }
        Action::Prev => app.switch_player(-1),
        Action::Next => app.switch_player(1),
        Action::Seek(ms) => {
            if let Some(p) = app.player.as_mut() {
                p.seek_to(ms);
            }
        }
    }
    ctx.request_repaint();
}

/// 没有封面时画一个方形底 + 音符。
fn music_placeholder(painter: &egui::Painter, rect: Rect) {
    painter.rect_filled(rect, egui::CornerRadius::same(12), Color32::from_gray(28));
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "♪",
        egui::FontId::proportional(rect.height() * 0.28),
        Color32::from_gray(90),
    );
}

fn dark_button(text: &'static str) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text)
            .color(Color32::from_gray(225))
            .size(14.0),
    )
    .fill(Color32::from_white_alpha(24))
    .corner_radius(egui::CornerRadius::same(8))
}

/// 可拖的进度条。只在松手 / 点击时返回目标位置，拖动过程中界面跟着手指走。
fn progress_bar(
    ui: &mut egui::Ui,
    rect: Rect,
    pos_ms: u64,
    dur_ms: u64,
    drag: &mut Option<f32>,
) -> Option<u64> {
    let resp = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    let track = Rect::from_center_size(rect.center(), Vec2::new(rect.width(), 4.0));

    let frac = match *drag {
        Some(d) => d,
        None if dur_ms > 0 => (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0),
        None => 0.0,
    };

    painter.rect_filled(track, egui::CornerRadius::same(2), Color32::from_white_alpha(38));
    let filled = Rect::from_min_size(track.min, Vec2::new(track.width() * frac, track.height()));
    painter.rect_filled(filled, egui::CornerRadius::same(2), theme::GREEN);

    let knob = Pos2::new(track.left() + track.width() * frac, track.center().y);
    painter.circle_filled(
        knob,
        if resp.hovered() || drag.is_some() { 6.0 } else { 4.5 },
        Color32::WHITE,
    );

    let frac_at = |x: f32| ((x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);

    if resp.dragged() {
        if let Some(p) = resp.interact_pointer_pos() {
            *drag = Some(frac_at(p.x));
        }
        // 拖动中不 seek，避免每帧都去拆一次解码器
        return None;
    }
    if resp.drag_stopped() {
        if let Some(f) = drag.take() {
            return Some((f as f64 * dur_ms as f64) as u64);
        }
    }
    if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            return Some((frac_at(p.x) as f64 * dur_ms as f64) as u64);
        }
    }
    None
}
