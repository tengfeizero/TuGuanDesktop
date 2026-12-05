//! 应用状态机：首次设置 → 解锁 → 图库。
//!
//! 规则很简单：**没有解锁就不碰磁盘**。所有解密、解码都发到工作线程，
//! 主线程只做纹理上传和绘制。

use crate::jobs::{self, Job, JobSender};
use crate::theme;
use crate::ui;
use crate::ui::viewer::Viewer;
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tg_core::{Decoded, ImageMeta, Repository};

/// 窗口失焦多久后自动锁定。桌面端最常见的泄露场景就是「人离开、屏幕亮着」。
const AUTO_LOCK: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Screen {
    Setup,
    Unlock,
    Gallery,
}

pub struct App {
    pub root: PathBuf,
    pub repo: Option<Arc<Mutex<Repository>>>,
    pub screen: Screen,
    pub tx: JobSender,
    pub rx: Receiver<Job>,
    pub ctx: egui::Context,

    // 认证
    pub pw1: String,
    pub pw2: String,
    pub pw: String,
    pub auth_error: Option<String>,
    pub busy: bool,
    pub fails: u32,
    /// 密码框是否需要在下一帧自动获得焦点
    pub focus_pw: bool,

    // 图库
    pub metas: Vec<ImageMeta>,
    pub thumbs: HashMap<String, egui::TextureHandle>,
    pub thumb_pending: HashSet<String>,
    pub import_progress: Option<(usize, usize)>,
    pub renaming: Option<(String, String)>,
    pub deleting: Option<ImageMeta>,
    pub toast: Option<(String, Instant)>,

    // 查看器
    pub viewer: Option<Viewer>,

    // 自动锁定
    unfocused_since: Option<Instant>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, root: PathBuf) -> Self {
        theme::install(&cc.egui_ctx);
        let (tx, rx) = channel();

        let initialized = Repository::is_initialized(&root);
        let repo = if initialized {
            Repository::open(&root).ok().map(|r| Arc::new(Mutex::new(r)))
        } else {
            None
        };

        Self {
            root,
            repo,
            screen: if initialized {
                Screen::Unlock
            } else {
                Screen::Setup
            },
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            pw1: String::new(),
            pw2: String::new(),
            pw: String::new(),
            auth_error: None,
            busy: false,
            fails: 0,
            focus_pw: true,
            metas: Vec::new(),
            thumbs: HashMap::new(),
            thumb_pending: HashSet::new(),
            import_progress: None,
            renaming: None,
            deleting: None,
            toast: None,
            viewer: None,
            unfocused_since: None,
        }
    }

    pub fn notify(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    /// 锁定：清 DEK、清位图、回到解锁页。
    pub fn lock_now(&mut self) {
        if let Some(repo) = &self.repo {
            if let Ok(mut guard) = repo.lock() {
                guard.lock();
            }
        }
        self.metas.clear();
        self.thumbs.clear();
        self.thumb_pending.clear();
        self.viewer = None;
        self.renaming = None;
        self.deleting = None;
        self.pw.clear();
        self.auth_error = None;
        self.focus_pw = true;
        self.screen = Screen::Unlock;
        self.ctx.request_repaint();
    }

    // ---------- 后台任务 ----------

    pub fn submit_unlock(&mut self) {
        if self.busy {
            return;
        }
        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        let password = self.pw.clone();
        let ctx = self.ctx.clone();
        let tx = self.tx.clone();
        self.busy = true;
        self.auth_error = None;

        jobs::spawn(ctx, move || {
            let mut guard = match repo.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            match guard.unlock(&password) {
                Ok(()) => {
                    let metas = jobs::snapshot(&guard);
                    let _ = tx.send(Job::Unlocked(metas));
                }
                Err(e) => {
                    let _ = tx.send(Job::Failed(e.to_string()));
                }
            }
        });
    }

    pub fn submit_create(&mut self, password: String) {
        if self.busy {
            return;
        }
        let root = self.root.clone();
        let ctx = self.ctx.clone();
        let tx = self.tx.clone();
        self.busy = true;
        self.auth_error = None;

        jobs::spawn(ctx, move || match Repository::init(&root, &password) {
            Ok(repo) => {
                let metas = jobs::snapshot(&repo);
                let _ = tx.send(Job::Ready(Arc::new(Mutex::new(repo)), metas));
            }
            Err(e) => {
                let _ = tx.send(Job::Failed(e.to_string()));
            }
        });
    }

    pub fn request_thumb(&mut self, id: &str) {
        if self.thumbs.contains_key(id) || self.thumb_pending.contains(id) {
            return;
        }
        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        self.thumb_pending.insert(id.to_owned());
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let id = id.to_owned();
        jobs::spawn(ctx, move || {
            let bytes = match repo.lock() {
                Ok(g) => g.load_thumb_bytes(&id),
                Err(_) => return,
            };
            match bytes.and_then(|b| tg_core::decode_rgba(&b)) {
                Ok(decoded) => {
                    let _ = tx.send(Job::Thumb { id, decoded });
                }
                Err(_) => {
                    let _ = tx.send(Job::ThumbFailed(id));
                }
            }
        });
    }

    pub fn open_viewer(&mut self, meta: &ImageMeta) {
        let mut v = Viewer::new(meta);
        if let Some(tex) = self.thumbs.get(&meta.id) {
            v.set_preview(tex.clone());
        }
        self.viewer = Some(v);
        self.request_full(&meta.id);
    }

    pub fn request_full(&mut self, id: &str) {
        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        if let Some(v) = &mut self.viewer {
            if v.decoding {
                return;
            }
            v.decoding = true;
        }
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let id = id.to_owned();
        jobs::spawn(ctx, move || {
            let bytes = match repo.lock() {
                Ok(g) => g.load_original_bytes(&id),
                Err(_) => return,
            };
            match bytes.and_then(|b| tg_core::decode_rgba(&b)) {
                Ok(decoded) => {
                    let _ = tx.send(Job::Full { id, decoded });
                }
                Err(e) => {
                    let _ = tx.send(Job::Failed(e.to_string()));
                }
            }
        });
    }

    pub fn import_files(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        self.import_progress = Some((0, paths.len()));
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        jobs::spawn(ctx.clone(), move || {
            let mut guard = match repo.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let result = guard.import(&paths, |done, total, meta| {
                let _ = tx2.send(Job::Progress {
                    done,
                    total,
                    meta: meta.cloned(),
                });
                ctx2.request_repaint();
            });
            let metas = guard.list().to_vec();
            match result {
                Ok(outcome) => {
                    let _ = tx.send(Job::Imported(outcome));
                    let _ = tx.send(Job::Refreshed(metas));
                }
                Err(e) => {
                    let _ = tx.send(Job::Failed(e.to_string()));
                    let _ = tx.send(Job::Refreshed(metas));
                }
            }
        });
    }

    pub fn delete_image(&mut self, id: String) {
        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        jobs::spawn(ctx, move || {
            let result = match repo.lock() {
                Ok(mut g) => {
                    let r = g.delete(&id);
                    let metas = g.list().to_vec();
                    r.map(|_| metas)
                }
                Err(_) => return,
            };
            match result {
                Ok(metas) => {
                    let _ = tx.send(Job::Refreshed(metas));
                }
                Err(e) => {
                    let _ = tx.send(Job::Failed(e.to_string()));
                }
            }
        });
    }

    pub fn rename_image(&mut self, id: String, name: String) {
        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        jobs::spawn(ctx, move || {
            let result = match repo.lock() {
                Ok(mut g) => {
                    let r = g.rename(&id, &name);
                    let metas = g.list().to_vec();
                    r.map(|_| metas)
                }
                Err(_) => return,
            };
            match result {
                Ok(metas) => {
                    let _ = tx.send(Job::Refreshed(metas));
                }
                Err(e) => {
                    let _ = tx.send(Job::Failed(e.to_string()));
                }
            }
        });
    }

    /// 导入对话框：系统原生多选。
    pub fn pick_and_import(&mut self) {        let files = rfd::FileDialog::new()
            .add_filter(
                "图片",
                &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff"],
            )
            .set_title("选择要导入的图片")
            .pick_files();
        if let Some(paths) = files {
            self.import_files(paths);
        }
    }

    /// 导出：解密一份明文副本到用户选的位置。
    pub fn export_image(&mut self, id: String, name: String) {
        let Some(dest) = rfd::FileDialog::new()
            .set_title("导出图片")
            .set_file_name(&name)
            .save_file()
        else {
            return;
        };
        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        jobs::spawn(ctx, move || {
            let result = match repo.lock() {
                Ok(g) => g.export(&id, &dest),
                Err(_) => return,
            };
            let _ = match result {
                Ok(()) => tx.send(Job::Notice("已导出一份明文副本".into())),
                Err(e) => tx.send(Job::Failed(e.to_string())),
            };
        });
    }

    // ---------- 消息泵 ----------

    fn drain(&mut self) {
        while let Ok(job) = self.rx.try_recv() {
            match job {
                Job::Thumb { id, decoded } => {
                    self.thumb_pending.remove(&id);
                    if let Some(tex) = upload_texture(&self.ctx, &format!("thumb:{id}"), &decoded) {
                        self.thumbs.insert(id, tex);
                    }
                }
                Job::ThumbFailed(id) => {
                    self.thumb_pending.remove(&id);
                }
                Job::Full { id, decoded } => {
                    if let Some(v) = &mut self.viewer {
                        if v.id == id {
                            v.set_full(decoded);
                        }
                    }
                }
                Job::Progress { done, total, meta } => {
                    self.import_progress = Some((done, total));
                    if let Some(m) = meta {
                        if !self.metas.iter().any(|x| x.id == m.id) {
                            self.metas.insert(0, m);
                        }
                    }
                }
                Job::Imported(outcome) => {
                    self.import_progress = None;
                    self.notify(outcome.summary());
                }
                Job::Refreshed(metas) => {
                    let alive: HashSet<String> = metas.iter().map(|m| m.id.clone()).collect();
                    self.metas = metas;
                    self.thumbs.retain(|id, _| alive.contains(id));
                }
                Job::Unlocked(metas) => {
                    self.busy = false;
                    self.fails = 0;
                    self.pw.clear();
                    self.auth_error = None;
                    self.metas = metas;
                    self.screen = Screen::Gallery;
                }
                Job::Ready(repo, metas) => {
                    self.busy = false;
                    self.pw1.clear();
                    self.pw2.clear();
                    self.auth_error = None;
                    self.metas = metas;
                    self.repo = Some(repo);
                    self.screen = Screen::Gallery;
                }
                Job::Notice(msg) => {
                    self.notify(msg);
                }
                Job::Failed(msg) => {
                    self.busy = false;
                    if self.screen == Screen::Gallery {
                        self.notify(msg);
                    } else {
                        self.auth_error = Some(msg);
                        self.fails += 1;
                    }
                }
            }
        }
    }

    fn check_auto_lock(&mut self, ctx: &egui::Context) {
        if self.screen != Screen::Gallery {
            return;
        }
        let focused = ctx.input(|i| i.focused);
        if focused {
            self.unfocused_since = None;
            return;
        }
        let now = Instant::now();
        let since = *self.unfocused_since.get_or_insert(now);
        if now.duration_since(since) >= AUTO_LOCK {
            self.lock_now();
        } else {
            // 失焦时 egui 默认不再重绘，这里主动排队一次，保证计时器能走
            ctx.request_repaint_after(Duration::from_secs(2));
        }
    }
}

fn upload_texture(ctx: &egui::Context, key: &str, dec: &Decoded) -> Option<egui::TextureHandle> {
    if dec.width == 0 || dec.height == 0 || dec.rgba.is_empty() {
        return None;
    }
    let img = egui::ColorImage::from_rgba_unmultiplied(
        [dec.width as usize, dec.height as usize],
        &dec.rgba,
    );
    Some(ctx.load_texture(key.to_owned(), img, egui::TextureOptions::LINEAR))
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        #[cfg(debug_assertions)]
        self.debug_autologin();
        self.drain();
        self.check_auto_lock(&ctx);

        match self.screen {
            Screen::Setup => ui::setup::show(self, ui),
            Screen::Unlock => ui::unlock::show(self, ui),
            Screen::Gallery => {
                if self.viewer.is_some() {
                    ui::viewer::show(self, ui);
                } else {
                    ui::gallery::show(self, ui);
                }
            }
        }

        self.toast_ui(&ctx);
    }
}

impl App {
    /// 仅 debug 构建：`TUGUAN_DEBUG_PASSWORD` 存在时自动解锁，方便本地验收界面。
    /// release 包里这段不会编译进去。
    #[cfg(debug_assertions)]
    fn debug_autologin(&mut self) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static FIRED: AtomicBool = AtomicBool::new(false);
        if FIRED.load(Ordering::Relaxed) || self.screen != Screen::Unlock {
            return;
        }
        let Ok(pw) = std::env::var("TUGUAN_DEBUG_PASSWORD") else {
            return;
        };
        FIRED.store(true, Ordering::Relaxed);
        self.pw = pw;
        self.submit_unlock();
    }

    fn toast_ui(&mut self, ctx: &egui::Context) {        let Some((msg, at)) = self.toast.clone() else {
            return;
        };
        if at.elapsed() > Duration::from_secs(4) {
            self.toast = None;
            return;
        }
        let remaining = 4.0 - at.elapsed().as_secs_f32();
        let alpha = (remaining / 0.6).clamp(0.0, 1.0);
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -28.0])
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_black_alpha((210.0 * alpha) as u8))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(14, 9))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(msg)
                                .color(egui::Color32::WHITE)
                                .size(13.5),
                        );
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(120));
    }
}
