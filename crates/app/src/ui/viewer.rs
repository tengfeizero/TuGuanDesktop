//! 查看器：整图等比入屏 → 双指/滚轮放到 1:1 → 边界内拖动。
//!
//! 超长截图不能整张传成一张纹理（会超过 GPU 纹理上限），所以按 2048 的瓦片
//! 切分，只上传视口里真正看得见的几块。这也是手机端 Canvas 局部绘制的同一思路。

use crate::app::App;
use eframe::egui;
use egui::{Color32, Pos2, Rect, Sense, Vec2};
use std::collections::HashMap;
use std::sync::Arc;
use tg_core::{Decoded, MediaMeta};

const TILE_TARGET: u32 = 2048;
const MAX_TILES: usize = 48;
const MAX_UPLOAD_PER_FRAME: u32 = 2;

pub struct Viewer {
    pub id: String,
    pub name: String,
    pub meta_w: u32,
    pub meta_h: u32,
    /// 相对「全图入屏」的倍数，1.0 = 适应窗口
    pub zoom: f32,
    pub pan: Vec2,
    pub image: Option<Arc<Decoded>>,
    preview: Option<egui::TextureHandle>,
    tiles: HashMap<(i32, i32), egui::TextureHandle>,
    used: HashMap<(i32, i32), u64>,
    frame: u64,
    uploaded: u32,
    pub decoding: bool,
    opened_at: f64,
}

impl Viewer {
    pub fn new(meta: &MediaMeta) -> Self {
        Self {
            id: meta.id.clone(),
            name: meta.name.clone(),
            meta_w: meta.width,
            meta_h: meta.height,
            zoom: 1.0,
            pan: Vec2::ZERO,
            image: None,
            preview: None,
            tiles: HashMap::new(),
            used: HashMap::new(),
            frame: 0,
            uploaded: 0,
            decoding: false,
            opened_at: 0.0,
        }
    }

    pub fn set_preview(&mut self, tex: egui::TextureHandle) {
        self.preview = Some(tex);
    }

    pub fn set_full(&mut self, decoded: Decoded) {
        if self.meta_w == 0 || self.meta_h == 0 {
            self.meta_w = decoded.width;
            self.meta_h = decoded.height;
        }
        self.image = Some(Arc::new(decoded));
        self.tiles.clear();
        self.used.clear();
        self.decoding = false;
    }

    fn intrinsic(&self) -> (u32, u32) {
        if let Some(img) = &self.image {
            return (img.width, img.height);
        }
        if self.meta_w > 0 && self.meta_h > 0 {
            return (self.meta_w, self.meta_h);
        }
        if let Some(t) = &self.preview {
            let s = t.resolution_vec2();
            return (s.x as u32, s.y as u32);
        }
        (0, 0)
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    // 上一张 / 下一张只在当前浏览范围（分类 + 文件夹）里走
    let ids: Vec<String> = app
        .browse_items()
        .into_iter()
        .filter(|m| m.kind.is_image())
        .map(|m| m.id)
        .collect();
    let mut close = false;
    let mut switch: Option<String> = None;

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }

    if let Some(cur) = app
        .viewer
        .as_ref()
        .and_then(|v| ids.iter().position(|x| *x == v.id))
    {
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) && cur + 1 < ids.len() {
            switch = Some(ids[cur + 1].clone());
        }
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) && cur > 0 {
            switch = Some(ids[cur - 1].clone());
        }
    }

    {
        let Some(v) = app.viewer.as_mut() else { return };
        let now = ctx.input(|i| i.time);
        if v.opened_at == 0.0 {
            v.opened_at = now;
        }
        v.frame += 1;
        v.uploaded = 0;

        egui::CentralPanel::no_frame()
            .frame(
                egui::Frame::new()
                    .fill(Color32::BLACK)
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(ui, |ui| {
                let rect = ui.available_rect_before_wrap();
                let resp = ui.allocate_rect(rect, Sense::click_and_drag());
                let painter = ui.painter_at(rect);

                draw(v, ui, &painter, rect, &resp);

                if chrome(v, ui, rect, now) {
                    close = true;
                }
            });
    }

    if let Some(id) = switch {
        if let Some(meta) = app.browse_items().into_iter().find(|m| m.id == id) {
            if let Some(v) = &mut app.viewer {
                v.id = meta.id.clone();
                v.name = meta.name.clone();
                v.meta_w = meta.width;
                v.meta_h = meta.height;
                v.zoom = 1.0;
                v.pan = Vec2::ZERO;
                v.image = None;
                v.tiles.clear();
                v.used.clear();
                v.decoding = false;
                v.opened_at = 0.0;
                v.preview = app.thumbs.get(&meta.id).cloned();
            }
            app.request_full(&meta.id);
        }
    }

    if close {
        app.viewer = None;
    }
}

fn draw(
    v: &mut Viewer,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    rect: Rect,
    resp: &egui::Response,
) {
    let (iw, ih) = v.intrinsic();
    if iw == 0 || ih == 0 {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "正在解密…",
            egui::FontId::proportional(13.0),
            Color32::from_gray(150),
        );
        return;
    }

    let (fw, fh) = (iw as f32, ih as f32);
    // fit <= 1：小图不放大，只按原始尺寸居中
    let fit = (rect.width() / fw).min(rect.height() / fh).min(1.0);
    if fit <= 0.0 {
        return;
    }
    let max_zoom = (1.0 / fit).max(1.0);

    // —— 手势 ——
    let mut anchor = rect.center();
    if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
        anchor = p;
    }

    let mut factor: f32 = 1.0;
    if resp.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.5 {
            factor *= (scroll * 0.0015).exp();
        }
    }
    let pinch = ui.input(|i| i.zoom_delta());
    if (pinch - 1.0).abs() > 1e-3 {
        factor *= pinch;
    }

    if (factor - 1.0).abs() > 1e-4 {
        let scale_before = fit * v.zoom;
        let origin_before = rect.center() - Vec2::new(fw, fh) * scale_before * 0.5 + v.pan;
        // 锚点在图片坐标里的位置，缩放后要回到同一个屏幕点
        let anchor_img = (anchor - origin_before) / scale_before;

        v.zoom = (v.zoom * factor).clamp(1.0, max_zoom);
        let scale_after = fit * v.zoom;
        let origin_after = rect.center() - Vec2::new(fw, fh) * scale_after * 0.5 + v.pan;
        v.pan += anchor - (origin_after + anchor_img * scale_after);
    }

    if resp.dragged() {
        v.pan += resp.drag_delta();
    }

    if resp.double_clicked() {
        if v.zoom > 1.05 {
            v.zoom = 1.0;
            v.pan = Vec2::ZERO;
        } else {
            let scale_before = fit * v.zoom;
            let origin_before = rect.center() - Vec2::new(fw, fh) * scale_before * 0.5 + v.pan;
            let anchor_img = (anchor - origin_before) / scale_before;
            v.zoom = max_zoom;
            let scale_after = fit * v.zoom;
            let origin_after = rect.center() - Vec2::new(fw, fh) * scale_after * 0.5 + v.pan;
            v.pan += anchor - (origin_after + anchor_img * scale_after);
        }
    }

    // —— 边界 ——
    let scale = fit * v.zoom;
    let disp = Vec2::new(fw, fh) * scale;
    let half = ((disp - rect.size()) * 0.5).max(Vec2::ZERO);
    v.pan.x = v.pan.x.clamp(-half.x, half.x);
    v.pan.y = v.pan.y.clamp(-half.y, half.y);

    let origin = rect.center() - disp * 0.5 + v.pan;

    // —— 绘制 ——
    if let Some(img) = v.image.clone() {
        draw_tiles(v, ui, painter, rect, origin, scale, fw, fh, &img);
    } else if let Some(tex) = &v.preview {
        let dst = Rect::from_min_size(origin, disp);
        painter.image(
            tex.id(),
            dst,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    if resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tiles(
    v: &mut Viewer,
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: Rect,
    origin: Pos2,
    scale: f32,
    fw: f32,
    fh: f32,
    img: &Arc<Decoded>,
) {
    let max_side = ui.input(|i| i.max_texture_side) as u32;
    let tile = TILE_TARGET.min(max_side.max(512)) as f32;

    // 视口里可见的图片像素范围
    let x0 = ((rect.left() - origin.x) / scale).clamp(0.0, fw);
    let x1 = ((rect.right() - origin.x) / scale).clamp(0.0, fw);
    let y0 = ((rect.top() - origin.y) / scale).clamp(0.0, fh);
    let y1 = ((rect.bottom() - origin.y) / scale).clamp(0.0, fh);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let tx0 = (x0 / tile).floor() as i32;
    let tx1 = ((x1 / tile).ceil() as i32 - 1).max(tx0);
    let ty0 = (y0 / tile).floor() as i32;
    let ty1 = ((y1 / tile).ceil() as i32 - 1).max(ty0);

    let visible = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1));

    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let key = (tx, ty);
            let tile_rect = Rect::from_min_max(
                Pos2::new(tx as f32 * tile, ty as f32 * tile),
                Pos2::new(
                    ((tx as f32 + 1.0) * tile).min(fw),
                    ((ty as f32 + 1.0) * tile).min(fh),
                ),
            );
            let vis = tile_rect.intersect(visible);
            if vis.width() <= 0.0 || vis.height() <= 0.0 {
                continue;
            }

            if !v.tiles.contains_key(&key) && !ensure_tile(v, ui, img, key, tile) {
                continue;
            }
            v.used.insert(key, v.frame);

            let Some(tex) = v.tiles.get(&key) else {
                continue;
            };

            let uv = Rect::from_min_max(
                Pos2::new(
                    (vis.left() - tile_rect.left()) / tile_rect.width(),
                    (vis.top() - tile_rect.top()) / tile_rect.height(),
                ),
                Pos2::new(
                    (vis.right() - tile_rect.left()) / tile_rect.width(),
                    (vis.bottom() - tile_rect.top()) / tile_rect.height(),
                ),
            );
            let dst = Rect::from_min_max(
                origin + vis.min.to_vec2() * scale,
                origin + vis.max.to_vec2() * scale,
            );
            // 轻微外扩，遮住相邻瓦片之间的亚像素缝隙
            painter.image(tex.id(), dst.expand(0.5), uv, Color32::WHITE);
        }
    }

    // 用不到的瓦片定期释放，避免显存无限增长
    if v.tiles.len() > MAX_TILES {
        let mut keys: Vec<(i32, i32)> = v.tiles.keys().cloned().collect();
        keys.sort_by_key(|k| v.used.get(k).copied().unwrap_or(0));
        let drop_count = v.tiles.len() - MAX_TILES;
        for k in keys.into_iter().take(drop_count) {
            v.tiles.remove(&k);
            v.used.remove(&k);
        }
    }
}

fn ensure_tile(
    v: &mut Viewer,
    ui: &egui::Ui,
    img: &Arc<Decoded>,
    key: (i32, i32),
    tile: f32,
) -> bool {
    if v.uploaded >= MAX_UPLOAD_PER_FRAME {
        return false;
    }
    let tile = tile as u32;
    let x0 = (key.0.max(0) as u32) * tile;
    let y0 = (key.1.max(0) as u32) * tile;
    if x0 >= img.width || y0 >= img.height {
        return false;
    }
    let w = tile.min(img.width - x0);
    let h = tile.min(img.height - y0);

    let mut px = Vec::with_capacity((w * h * 4) as usize);
    let stride = (img.width * 4) as usize;
    for y in 0..h {
        let start = (y0 + y) as usize * stride + (x0 * 4) as usize;
        px.extend_from_slice(&img.rgba[start..start + (w * 4) as usize]);
    }

    let color = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px);
    let tex = ui.ctx().load_texture(
        format!("tile:{}:{}:{}", v.id, key.0, key.1),
        color,
        egui::TextureOptions::LINEAR,
    );
    v.tiles.insert(key, tex);
    v.uploaded += 1;
    true
}

/// 顶部文件名、关闭按钮、底部操作提示。返回 true 表示用户点了关闭。
fn chrome(v: &mut Viewer, ui: &mut egui::Ui, rect: Rect, now: f64) -> bool {
    let mut close = false;
    let bar_h = 46.0;
    let top = Rect::from_min_size(rect.min, Vec2::new(rect.width(), bar_h));
    let painter = ui.painter_at(top);
    // 真正的上下渐隐：顶部深、底部透明，既压住图片又不闷
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(top.left_top(), Color32::from_black_alpha(150));
    mesh.colored_vertex(top.right_top(), Color32::from_black_alpha(150));
    mesh.colored_vertex(top.left_bottom(), Color32::TRANSPARENT);
    mesh.colored_vertex(top.right_bottom(), Color32::TRANSPARENT);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    painter.add(egui::Shape::mesh(mesh));

    // 文件名直接用 painter 左对齐画：ui.put(Label) 会在给定 rect 内居中，位置不可控
    let name_width = (rect.width() - 150.0).max(80.0);
    let mut job = egui::text::LayoutJob::single_section(
        v.name.clone(),
        egui::TextFormat {
            font_id: egui::FontId::proportional(13.5),
            color: Color32::from_gray(235),
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: name_width,
        max_rows: 1,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    painter.galley(
        Pos2::new(
            rect.left() + 16.0,
            rect.top() + 12.0 + (22.0 - galley.size().y) * 0.5,
        ),
        galley,
        Color32::WHITE,
    );

    let close_rect = Rect::from_min_size(
        Pos2::new(rect.right() - 76.0, rect.top() + 9.0),
        Vec2::new(60.0, 28.0),
    );
    let btn = egui::Button::new(
        egui::RichText::new("关闭")
            .size(13.0)
            .color(Color32::from_gray(230)),
    )
    .fill(Color32::from_black_alpha(120))
    .corner_radius(egui::CornerRadius::same(7));
    if ui.put(close_rect, btn).clicked() {
        close = true;
    }

    if v.decoding {
        painter.text(
            Pos2::new(rect.right() - 96.0, rect.top() + 20.0),
            egui::Align2::RIGHT_CENTER,
            "解码中",
            egui::FontId::proportional(11.5),
            Color32::from_gray(160),
        );
    }

    let hint_age = now - v.opened_at;
    if hint_age < 5.0 {
        let alpha = ((5.0 - hint_age) / 1.0).clamp(0.0, 1.0);
        // 底部提示要用整屏的 painter，顶部那个被裁到 46px 了
        let full = ui.painter_at(rect);
        let color = Color32::from_white_alpha((190.0 * alpha) as u8);
        let galley = full.layout(
            "滚轮缩放 · 拖动平移 · 双击 1:1 · ← → 切换 · Esc 关闭".to_owned(),
            egui::FontId::proportional(12.0),
            color,
            f32::INFINITY,
        );
        let size = galley.size();
        let center = Pos2::new(rect.center().x, rect.bottom() - 28.0);
        // 深色药丸衬底：提示压在浅色图片上时也读得清
        let bg = Rect::from_center_size(center, size + Vec2::new(26.0, 13.0));
        full.rect_filled(
            bg,
            egui::CornerRadius::same(11),
            Color32::from_black_alpha((120.0 * alpha) as u8),
        );
        full.galley(
            Pos2::new(
                bg.center().x - size.x * 0.5,
                bg.center().y - size.y * 0.5,
            ),
            galley,
            color,
        );
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    close
}
