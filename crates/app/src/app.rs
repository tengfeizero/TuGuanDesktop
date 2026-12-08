//! 应用状态机：首次设置 → 解锁 → 图库。
//!
//! 规则很简单：**没有解锁就不碰磁盘**。所有解密、解码都发到工作线程，
//! 主线程只做纹理上传和绘制。

use crate::jobs::{self, Job, JobSender};
use crate::media;
use crate::theme;
use crate::ui;
use crate::ui::player::Player;
use crate::ui::viewer::Viewer;
use crate::win::tray::{self, TrayCmd, TrayHandle};
use crate::win::{self, dpapi};
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tg_core::{Decoded, MediaFolder, MediaKind, MediaMeta, Repository};

/// 窗口失焦多久后自动锁定：人走开、切到别的应用，屏幕还亮着。
const AUTO_LOCK_UNFOCUSED: Duration = Duration::from_secs(3 * 60);
/// 完全没有键鼠输入多久后锁定：人还坐着，但已经很久没看图了。
const AUTO_LOCK_IDLE: Duration = Duration::from_secs(10 * 60);
/// 前几次输错不惩罚，从第 `FREE_ATTEMPTS + 1` 次开始指数退避。
const FREE_ATTEMPTS: u32 = 4;
/// 退避上限。
const MAX_LOCKOUT: Duration = Duration::from_secs(300);

const IMAGE_EXT: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff"];
const AUDIO_EXT: &[&str] = &["mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma", "aiff"];
const VIDEO_EXT: &[&str] = &["mp4", "m4v", "mov", "mkv", "webm", "avi", "3gp", "ts", "wmv"];

/// 空闲锁定阈值。debug 下允许用环境变量压到几秒，方便验收这条链路。
fn idle_limit() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(d) = debug_secs("TUGUAN_DEBUG_IDLE_SECS") {
        return d;
    }
    AUTO_LOCK_IDLE
}

fn unfocused_limit() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(d) = debug_secs("TUGUAN_DEBUG_UNFOCUSED_SECS") {
        return d;
    }
    AUTO_LOCK_UNFOCUSED
}

#[cfg(debug_assertions)]
fn debug_secs(key: &str) -> Option<Duration> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_secs)
}

/// 输错 `fails` 次之后要等多久才能再试。
///
/// 前 `FREE_ATTEMPTS` 次不罚（手抖是常态），之后 1、2、4、8… 秒翻倍，
/// 封顶 5 分钟。真正挡爆破的是 Argon2 的串行成本，这里只是把脚本化重试
/// 的手速压到没有意义。
fn lockout_delay(fails: u32) -> Option<Duration> {
    if fails <= FREE_ATTEMPTS {
        return None;
    }
    let step = (fails - FREE_ATTEMPTS).saturating_sub(1).min(9);
    Some(Duration::from_secs(1u64 << step).min(MAX_LOCKOUT))
}

/// 图库顶部那三段：图片 / 音频 / 视频。进入主界面默认「图片」。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Filter {
    #[default]
    Image,
    Audio,
    Video,
}

impl Filter {
    pub const ALL: [Filter; 3] = [Filter::Image, Filter::Audio, Filter::Video];

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "图片",
            Self::Audio => "音频",
            Self::Video => "视频",
        }
    }

    pub fn accepts(self, kind: MediaKind) -> bool {
        match self {
            Self::Image => kind.is_image(),
            Self::Audio => kind.is_audio(),
            Self::Video => kind.is_video(),
        }
    }

    pub fn to_kind(self) -> MediaKind {
        match self {
            Self::Image => MediaKind::Image,
            Self::Audio => MediaKind::Audio,
            Self::Video => MediaKind::Video,
        }
    }
}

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
    /// 解锁页的「在这台电脑上免密打开」勾选状态
    pub remember_me: bool,
    /// 本机凭据是否已存在（`local-key.bin`）
    pub local_key: bool,
    /// 输错太多次时的封禁截止时间
    pub blocked_until: Option<Instant>,

    // 图库
    pub metas: Vec<MediaMeta>,
    pub folders: Vec<MediaFolder>,
    /// 顶部筛选
    pub filter: Filter,
    /// 当前进入的文件夹；`None` 表示该分类下的「未归类」根层
    pub open_folder_id: Option<String>,
    pub thumbs: HashMap<String, egui::TextureHandle>,
    pub thumb_pending: HashSet<String>,
    pub import_progress: Option<(usize, usize)>,
    pub renaming: Option<(String, String)>,
    pub deleting: Option<MediaMeta>,
    /// 「修改主密码」对话框
    pub changing_pw: Option<PwChange>,
    pub toast: Option<(String, Instant)>,

    // 文件夹对话框
    /// 新建文件夹：`Some(名称缓冲)`
    pub creating_folder: Option<String>,
    /// 重命名文件夹：`Some((id, 当前名))`
    pub renaming_folder: Option<(String, String)>,
    pub deleting_folder: Option<MediaFolder>,
    /// 「移动到文件夹」对话框的目标条目
    pub moving: Option<MediaMeta>,

    // 查看器（图片）
    pub viewer: Option<Viewer>,
    // 播放页（音视频）
    pub player: Option<Player>,

    // 自动锁定
    unfocused_since: Option<Instant>,
    /// 最近一次键鼠活动时间，空闲锁定靠它
    last_input: Instant,

    // 窗口 / 托盘
    hwnd: Option<isize>,
    /// 是否成功设置了「排除捕获」（防截屏）
    pub capture_excluded: bool,
    tray: Option<TrayHandle>,
    tray_rx: Option<Receiver<TrayCmd>>,
    tray_tip: String,
    /// 窗口当前是否藏在托盘里
    hidden: bool,
    /// 允许真正退出（用户点了退出，或托盘不可用时的兜底）
    allow_close: bool,
}

/// 「修改主密码」对话框的状态。关闭时记得 `clear()`，别把明文留在内存里。
pub struct PwChange {
    pub old: String,
    pub new1: String,
    pub new2: String,
    pub error: Option<String>,
    pub busy: bool,
}

impl PwChange {
    fn new() -> Self {
        Self {
            old: String::new(),
            new1: String::new(),
            new2: String::new(),
            error: None,
            busy: false,
        }
    }

    pub fn clear(&mut self) {
        self.old.clear();
        self.new1.clear();
        self.new2.clear();
        self.error = None;
    }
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
        let local_key = initialized && tg_core::has_local_key(&root);
        // 仅 debug：让验收脚本能直接打开「本机免密」这条链路
        #[cfg(debug_assertions)]
        let remember = std::env::var("TUGUAN_DEBUG_REMEMBER").is_ok_and(|v| v == "1");
        #[cfg(not(debug_assertions))]
        let remember = false;
        let remember_me = local_key || remember;

        let mut app = Self {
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
            remember_me,
            local_key,
            blocked_until: None,
            metas: Vec::new(),
            folders: Vec::new(),
            filter: Filter::Image,
            open_folder_id: None,
            thumbs: HashMap::new(),
            thumb_pending: HashSet::new(),
            import_progress: None,
            renaming: None,
            deleting: None,
            changing_pw: None,
            toast: None,
            creating_folder: None,
            renaming_folder: None,
            deleting_folder: None,
            moving: None,
            viewer: None,
            player: None,
            unfocused_since: None,
            last_input: Instant::now(),
            hwnd: None,
            capture_excluded: false,
            tray: None,
            tray_rx: None,
            tray_tip: String::new(),
            hidden: false,
            allow_close: false,
        };

        // 本机凭据存在就直接开锁，连密码框都不用露出来
        if app.screen == Screen::Unlock && app.local_key {
            app.try_local_unlock();
        }
        // 仅 debug：把「已输错 N 次」的状态摆出来，方便截图验收倒计时界面
        #[cfg(debug_assertions)]
        if let Ok(v) = std::env::var("TUGUAN_DEBUG_FAILS") {
            if let Ok(n) = v.parse::<u32>() {
                app.fails = n;
                if let Some(wait) = lockout_delay(n) {
                    app.blocked_until = Some(Instant::now() + wait);
                }
            }
        }
        app
    }

    pub fn notify(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    /// 锁定：清 DEK、清位图、回到解锁页。
    ///
    /// `reason` 会以 toast 形式说明为什么突然锁了（自动锁定最容易让人困惑），
    /// 手动点「锁定」时传 `None`。
    pub fn lock_now(&mut self, reason: Option<&str>) {
        if let Some(repo) = &self.repo {
            if let Ok(mut guard) = repo.lock() {
                guard.lock();
            }
        }
        self.metas.clear();
        self.folders.clear();
        self.open_folder_id = None;
        self.thumbs.clear();
        self.thumb_pending.clear();
        self.viewer = None;
        // 播放器一 drop，Sink 就停，解密读取器与 DEK 副本一起清零
        self.player = None;
        self.renaming = None;
        self.deleting = None;
        self.creating_folder = None;
        self.renaming_folder = None;
        self.deleting_folder = None;
        self.moving = None;
        // 对话框里存着明文密码，锁定时必须一起清掉
        self.changing_pw = None;
        self.pw.clear();
        self.auth_error = None;
        self.focus_pw = true;
        self.remember_me = self.local_key;
        self.screen = Screen::Unlock;
        if let Some(r) = reason {
            self.notify(r);
        }
        self.update_tray_tip();
        self.ctx.request_repaint();
    }

    /// 距离可以再次尝试解锁还有几秒（没有封禁则返回 `None`）。
    pub fn lockout_remaining(&self) -> Option<u64> {
        let until = self.blocked_until?;
        let now = Instant::now();
        if until <= now {
            return None;
        }
        Some((until - now).as_secs() + 1)
    }

    fn register_failure(&mut self) {
        self.fails += 1;
        if let Some(wait) = lockout_delay(self.fails) {
            self.blocked_until = Some(Instant::now() + wait);
            log::info!("解锁连续失败 {} 次，等待 {} 秒", self.fails, wait.as_secs());
        } else {
            log::info!("解锁失败 {} 次", self.fails);
        }
    }

    /// 用本机凭据（DPAPI）免密解锁。返回是否成功。
    ///
    /// 密文只在这台机器 + 这个 Windows 用户下能解开；换个地方就会失败，
    /// 此时把没用的残骸清掉，避免每次启动都白试一次。
    pub fn try_local_unlock(&mut self) -> bool {
        let Some(raw) = tg_core::load_local_key(&self.root) else {
            return false;
        };
        let dek = match dpapi::unseal(&raw) {
            Ok(d) if d.len() == tg_core::KEY_LEN => d,
            _ => {
                let _ = tg_core::clear_local_key(&self.root);
                self.local_key = false;
                self.remember_me = false;
                self.auth_error = Some("本机凭据在这台电脑上解不开，已清除，请用主密码".into());
                return false;
            }
        };

        let Some(repo) = self.repo.clone() else {
            return false;
        };
        let mut key = [0u8; tg_core::KEY_LEN];
        key.copy_from_slice(&dek);
        let lib = match repo.lock() {
            Ok(mut guard) => match guard.unlock_with_dek(key) {
                Ok(()) => jobs::snapshot(&guard),
                Err(_) => {
                    drop(guard);
                    let _ = tg_core::clear_local_key(&self.root);
                    self.local_key = false;
                    self.remember_me = false;
                    self.auth_error =
                        Some("本机凭据与图库不匹配，已清除，请用主密码".into());
                    return false;
                }
            },
            Err(_) => return false,
        };

        self.metas = lib.metas;
        self.folders = lib.folders;
        self.screen = Screen::Gallery;
        self.notify("已用本机凭据打开");
        self.update_tray_tip();
        true
    }

    /// 把当前 DEK 交给 DPAPI 再包一份存好（在后台线程做，不卡界面）。
    fn persist_local_key(&mut self) {
        let Some(repo) = self.repo.clone() else { return };
        let root = self.root.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        jobs::spawn(ctx, move || {
            let outcome = (|| -> std::result::Result<(), String> {
                let guard = repo.lock().map_err(|e| e.to_string())?;
                let blob = guard
                    .with_dek(|dek| dpapi::seal(dek))
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                tg_core::save_local_key(&root, &blob).map_err(|e| e.to_string())
            })();
            match &outcome {
                Ok(()) => log::info!("本机凭据已写入 {}", tg_core::local_key_path(&root).display()),
                Err(e) => log::warn!("本机凭据写入失败：{e}"),
            }
            let _ = tx.send(Job::LocalKeySaved(outcome.is_ok(), outcome.err()));
        });
    }

    fn update_tray_tip(&mut self) {
        let tip = match self.screen {
            Screen::Gallery if self.metas.is_empty() => "图管 · 图库是空的".to_owned(),
            Screen::Gallery => format!("图管 · {} 张照片", self.metas.len()),
            _ => "图管 · 已锁定".to_owned(),
        };
        if tip == self.tray_tip {
            return;
        }
        self.tray_tip = tip.clone();
        if let Some(t) = &self.tray {
            t.set_tip(tip);
        }
    }

    // ---------- 后台任务 ----------

    pub fn submit_unlock(&mut self) {
        if self.busy || self.lockout_remaining().is_some() {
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
                    let lib = jobs::snapshot(&guard);
                    let _ = tx.send(Job::Unlocked(lib));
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
                let lib = jobs::snapshot(&repo);
                let _ = tx.send(Job::Ready(Arc::new(Mutex::new(repo)), lib));
            }
            Err(e) => {
                let _ = tx.send(Job::Failed(e.to_string()));
            }
        });
    }

    /// 打开「修改主密码」对话框。
    pub fn open_password_dialog(&mut self) {
        self.changing_pw = Some(PwChange::new());
    }

    /// 修改主密码：后台验证旧密码并重新包裹 DEK，图库文件一个字节都不动。
    pub fn submit_change_password(&mut self) {
        let Some(dlg) = &mut self.changing_pw else {
            return;
        };
        if dlg.busy {
            return;
        }
        let old = dlg.old.clone();
        let new1 = dlg.new1.clone();
        let new2 = dlg.new2.clone();

        if old.is_empty() {
            dlg.error = Some("请先输入当前主密码".into());
            return;
        }
        if new1.chars().count() < tg_core::MIN_PASSWORD_LEN {
            dlg.error = Some(format!("新密码至少 {} 位", tg_core::MIN_PASSWORD_LEN));
            return;
        }
        if new1 != new2 {
            dlg.error = Some("两次输入的新密码不一致".into());
            return;
        }
        if new1 == old {
            dlg.error = Some("新密码和当前密码一样，不用改".into());
            return;
        }
        dlg.error = None;
        dlg.busy = true;

        let repo = match &self.repo {
            Some(r) => r.clone(),
            None => return,
        };
        let ctx = self.ctx.clone();
        let tx = self.tx.clone();

        jobs::spawn(ctx, move || {
            let mut guard = match repo.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let res = guard
                .set_password(&old, &new1)
                .map_err(|e| e.to_string());
            let _ = tx.send(Job::PasswordChanged(res));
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

    pub fn open_viewer(&mut self, meta: &MediaMeta) {
        let mut v = Viewer::new(meta);
        if let Some(tex) = self.thumbs.get(&meta.id) {
            v.set_preview(tex.clone());
        }
        self.viewer = Some(v);
        self.request_full(&meta.id);
    }

    /// 打开播放页。图片走 [`App::open_viewer`]，这里只接音视频。
    pub fn open_player(&mut self, meta: &MediaMeta) {
        if meta.kind.is_image() {
            self.open_viewer(meta);
            return;
        }
        self.viewer = None;
        self.player = Some(Player::new(meta));
        self.load_player(&meta.id);
    }

    /// 去拿解密读取器。拿到后在 `drain` 里建播放器——解密在主线程外做，
    /// 建设备（音频输出 / MF 源）放在主线程（一次性几十毫秒，比跨线程搬
    /// `Sink`、`IMFSourceReader` 稳）。
    fn load_player(&mut self, id: &str) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        // 视频要两条读取器：画面一条、音轨一条
        let count = self
            .player
            .as_ref()
            .map(|p| if p.meta.kind.is_video() { 2 } else { 1 })
            .unwrap_or(1);
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let id = id.to_owned();
        jobs::spawn(ctx, move || {
            let readers = match repo.lock() {
                Ok(g) => {
                    let mut out = Vec::with_capacity(count);
                    let mut err = None;
                    for _ in 0..count {
                        match g.open_reader(&id) {
                            Ok(r) => out.push(r),
                            Err(e) => {
                                err = Some(e.to_string());
                                break;
                            }
                        }
                    }
                    match err {
                        Some(e) => Err(e),
                        None => Ok(out),
                    }
                }
                Err(_) => Err("内部锁异常".to_string()),
            };
            let _ = tx.send(Job::ReaderOpened { id, readers });
        });
    }

    /// 当前浏览范围里的条目：当前分类 + 当前文件夹（或未归类）。
    pub fn browse_items(&self) -> Vec<MediaMeta> {
        self.metas
            .iter()
            .filter(|m| self.filter.accepts(m.kind))
            .filter(|m| match &self.open_folder_id {
                Some(fid) => m.folder_id.as_deref() == Some(fid.as_str()),
                None => m.folder_id.is_none(),
            })
            .cloned()
            .collect()
    }

    /// 当前分类下的文件夹。
    pub fn folders_of_kind(&self) -> Vec<MediaFolder> {
        let kind = self.filter.to_kind();
        self.folders.iter().filter(|f| f.kind == kind).cloned().collect()
    }

    /// 播放列表：当前浏览范围内、同一条目的类型。上下曲就在这里面走。
    pub fn playlist_of(&self, kind: MediaKind) -> Vec<MediaMeta> {
        self.browse_items()
            .into_iter()
            .filter(|m| m.kind == kind)
            .collect()
    }

    /// 切换分类 tab 时退回文件夹根层，避免停留在另一类型的文件夹里。
    pub fn set_filter(&mut self, f: Filter) {
        if self.filter != f {
            self.filter = f;
            self.open_folder_id = None;
        }
    }

    /// 在当前分类下新建文件夹。`name` 为空则不动作。
    pub fn create_folder(&mut self, name: String) {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            self.notify("文件夹名称不能为空");
            return;
        }
        let Some(repo) = self.repo.clone() else { return };
        let kind = self.filter.to_kind();
        let outcome = match repo.lock() {
            Ok(mut g) => {
                let r = g.create_folder(&trimmed, kind);
                self.folders = g.list_folders().to_vec();
                r
            }
            Err(_) => {
                self.notify("内部锁异常");
                return;
            }
        };
        match outcome {
            Ok(folder) => self.notify(format!("已新建文件夹「{}」", folder.name)),
            Err(e) => self.notify(e.to_string()),
        }
    }

    pub fn rename_folder(&mut self, id: String, name: String) {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            self.notify("文件夹名称不能为空");
            return;
        }
        let Some(repo) = self.repo.clone() else { return };
        let outcome = match repo.lock() {
            Ok(mut g) => {
                let r = g.rename_folder(&id, &trimmed);
                self.folders = g.list_folders().to_vec();
                r
            }
            Err(_) => {
                self.notify("内部锁异常");
                return;
            }
        };
        match outcome {
            Ok(()) => self.notify("已重命名文件夹"),
            Err(e) => self.notify(e.to_string()),
        }
    }

    /// 删除文件夹：里面的条目退回「未归类」，不删媒体本体。
    pub fn delete_folder(&mut self, id: String) {
        let Some(repo) = self.repo.clone() else { return };
        let outcome = match repo.lock() {
            Ok(mut g) => {
                let r = g.delete_folder(&id);
                self.folders = g.list_folders().to_vec();
                self.metas = g.list().to_vec();
                r
            }
            Err(_) => {
                self.notify("内部锁异常");
                return;
            }
        };
        match outcome {
            Ok(()) => {
                if self.open_folder_id.as_deref() == Some(id.as_str()) {
                    self.open_folder_id = None;
                }
                self.notify("已删除文件夹，内容退回未归类");
            }
            Err(e) => self.notify(e.to_string()),
        }
    }

    pub fn move_to_folder(&mut self, media_id: String, folder_id: Option<String>) {
        let Some(repo) = self.repo.clone() else { return };
        let target = folder_id.as_deref();
        let outcome = match repo.lock() {
            Ok(mut g) => {
                let r = g.move_to_folder(&media_id, target);
                self.metas = g.list().to_vec();
                r
            }
            Err(_) => {
                self.notify("内部锁异常");
                return;
            }
        };
        match outcome {
            Ok(()) => self.notify(if target.is_some() {
                "已移入文件夹"
            } else {
                "已移出文件夹"
            }),
            Err(e) => self.notify(e.to_string()),
        }
    }

    /// 上一个 / 下一个。找不到就原地不动。
    pub fn switch_player(&mut self, delta: i32) {
        let Some(cur) = self.player.as_ref().map(|p| p.meta.clone()) else {
            return;
        };
        let list = self.playlist_of(cur.kind);
        let Some(pos) = list.iter().position(|m| m.id == cur.id) else {
            return;
        };
        let target = pos as i32 + delta;
        if target < 0 || target as usize >= list.len() {
            return;
        }
        let next = list[target as usize].clone();
        self.player = Some(Player::new(&next));
        self.load_player(&next.id);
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
        // 在文件夹里点导入就直接归档进去
        let folder_id = self.open_folder_id.clone();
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
            let result = guard.import_media(
                &paths,
                folder_id.as_deref(),
                |path| media::probe(path, MediaKind::from_name(&path.to_string_lossy())),
                |done, total, meta| {
                let _ = tx2.send(Job::Progress {
                    done,
                    total,
                    meta: meta.cloned(),
                });
                ctx2.request_repaint();
                },
            );
            let lib = jobs::snapshot(&guard);
            match result {
                Ok(outcome) => {
                    let _ = tx.send(Job::Imported(outcome));
                    let _ = tx.send(Job::Refreshed(lib));
                }
                Err(e) => {
                    let _ = tx.send(Job::Failed(e.to_string()));
                    let _ = tx.send(Job::Refreshed(lib));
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
                    let lib = jobs::snapshot(&g);
                    r.map(|_| lib)
                }
                Err(_) => return,
            };
            match result {
                Ok(lib) => {
                    let _ = tx.send(Job::Refreshed(lib));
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
                    let lib = jobs::snapshot(&g);
                    r.map(|_| lib)
                }
                Err(_) => return,
            };
            match result {
                Ok(lib) => {
                    let _ = tx.send(Job::Refreshed(lib));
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
            .add_filter("音频", AUDIO_EXT)
            .add_filter("视频", VIDEO_EXT)
            .add_filter("全部支持的格式", &[IMAGE_EXT, AUDIO_EXT, VIDEO_EXT].concat())
            .set_title("选择要导入的文件")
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
                Job::ReaderOpened { id, readers } => {
                    let Some(player) = &mut self.player else { continue };
                    // 换来换去时，迟到的旧结果直接丢
                    if player.meta.id != id {
                        continue;
                    }
                    let mut readers = match readers {
                        Ok(v) => v,
                        Err(e) => {
                            player.error = Some(e);
                            continue;
                        }
                    };
                    if player.meta.kind.is_video() {
                        let audio_reader = if readers.len() > 1 { readers.pop() } else { None };
                        let video_reader = readers.pop();
                        if let Some(vr) = video_reader {
                            let len = vr.len();
                            match media::video::VideoPlayer::open(
                                Box::new(vr),
                                len,
                                audio_reader,
                                player.meta.duration_ms,
                                player.meta.duration_ms,
                                &player.meta.name,
                            ) {
                                Ok(v) => {
                                    player.silent_hint = v.silent_reason.clone();
                                    player.video = Some(v);
                                    player.error = None;
                                }
                                Err(e) => player.error = Some(e),
                            }
                        }
                    } else if let Some(r) = readers.pop() {
                        match media::audio::AudioPlayer::open(r, player.meta.duration_ms) {
                            Ok(audio) => {
                                audio.play();
                                player.audio = Some(audio);
                                player.error = None;
                            }
                            Err(e) => player.error = Some(e),
                        }
                    }
                    self.ctx.request_repaint();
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
                Job::Refreshed(lib) => {
                    let alive: HashSet<String> = lib.metas.iter().map(|m| m.id.clone()).collect();
                    self.metas = lib.metas;
                    self.folders = lib.folders;
                    self.thumbs.retain(|id, _| alive.contains(id));
                }
                Job::Unlocked(lib) => {
                    self.busy = false;
                    self.fails = 0;
                    self.blocked_until = None;
                    self.pw.clear();
                    self.auth_error = None;
                    self.metas = lib.metas;
                    self.folders = lib.folders;
                    self.open_folder_id = None;
                    self.screen = Screen::Gallery;
                    // 勾了「在这台电脑上免密打开」就顺手把 DEK 再包一份存下
                    if self.remember_me {
                        self.persist_local_key();
                    } else if self.local_key {
                        let _ = tg_core::clear_local_key(&self.root);
                        self.local_key = false;
                    }
                    self.update_tray_tip();
                }
                Job::Ready(repo, lib) => {
                    self.busy = false;
                    self.pw1.clear();
                    self.pw2.clear();
                    self.auth_error = None;
                    self.metas = lib.metas;
                    self.folders = lib.folders;
                    self.repo = Some(repo);
                    self.screen = Screen::Gallery;
                    if self.remember_me {
                        self.persist_local_key();
                    }
                    self.update_tray_tip();
                }
                Job::Notice(msg) => {
                    self.notify(msg);
                }
                Job::PasswordChanged(res) => match res {
                    Ok(()) => {
                        if let Some(dlg) = &mut self.changing_pw {
                            dlg.clear();
                        }
                        self.changing_pw = None;
                        self.notify("主密码已修改，下次解锁用新密码");
                    }
                    Err(e) => {
                        if let Some(dlg) = &mut self.changing_pw {
                            dlg.busy = false;
                            dlg.error = Some(e);
                        }
                    }
                },
                Job::LocalKeySaved(ok, err) => {
                    if ok {
                        self.local_key = true;
                        self.notify("已开启本机免密");
                    } else {
                        self.local_key = false;
                        self.remember_me = false;
                        self.notify(format!(
                            "本机免密没能开启：{}",
                            err.unwrap_or_else(|| "未知原因".into())
                        ));
                    }
                }
                Job::Failed(msg) => {
                    self.busy = false;
                    if self.screen == Screen::Gallery {
                        self.notify(msg);
                    } else {
                        self.auth_error = Some(msg);
                        self.register_failure();
                    }
                }
            }
        }
    }

    /// 两条自动锁定线：失焦（人走开）+ 空闲（人还在但很久没动手）。
    fn check_auto_lock(&mut self, ctx: &egui::Context) {
        if self.screen != Screen::Gallery {
            return;
        }
        let now = Instant::now();

        // 任何键鼠事件都算「有人」，遍历一次事件列表即可
        let active = ctx.input(|i| !i.events.is_empty() || i.pointer.any_down());
        if active {
            self.last_input = now;
        }
        if now.duration_since(self.last_input) >= idle_limit() {
            self.lock_now(Some("空闲太久，已自动锁定"));
            return;
        }

        if ctx.input(|i| i.focused) {
            self.unfocused_since = None;
        } else {
            let since = *self.unfocused_since.get_or_insert(now);
            if now.duration_since(since) >= unfocused_limit() {
                self.lock_now(Some("窗口失焦超时，已自动锁定"));
                return;
            }
        }

        // 隐藏 / 失焦时 egui 默认不再重绘，这里主动排队，保证计时器能走
        ctx.request_repaint_after(Duration::from_secs(2));
    }

    /// 首次拿到窗口句柄后做三件平台相关的事：防截屏、托盘、窗口图标已在启动时设好。
    fn init_platform(&mut self, frame: &eframe::Frame) {
        if self.hwnd.is_some() {
            return;
        }
        if let Some(h) = win::hwnd_of(frame) {
            self.hwnd = Some(h);
            self.capture_excluded = win::exclude_from_capture(h);
            log::info!("防截屏（排除捕获）：{}", self.capture_excluded);
        }
        if let Some((handle, rx)) = tray::spawn("图管 · 已锁定", self.ctx.clone()) {
            self.tray = Some(handle);
            self.tray_rx = Some(rx);
            self.update_tray_tip();
        }
    }

    fn pump_tray(&mut self, ctx: &egui::Context) {
        let mut cmds = Vec::new();
        if let Some(rx) = &self.tray_rx {
            while let Ok(c) = rx.try_recv() {
                cmds.push(c);
            }
        }
        for cmd in cmds {
            match cmd {
                TrayCmd::Show => self.show_from_tray(ctx),
                TrayCmd::Lock => self.lock_now(None),
                TrayCmd::Quit => {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    /// 把窗口藏到托盘，而不是退出。没有托盘可用时老实退出。
    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        if self.tray.is_none() {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // 藏起来之前先锁上：窗口可能被截屏工具/远程桌面盯着
        if self.screen == Screen::Gallery {
            self.lock_now(None);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        // 隐藏后仍要跑逻辑（空闲锁定、托盘命令），否则计时器会停摆
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        self.hidden = true;
        if let Some(t) = &self.tray {
            t.balloon(
                "图管仍在运行",
                "双击托盘图标重新打开；托盘菜单里的「退出」才会真正结束程序",
            );
        }
    }

    fn show_from_tray(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.hidden = false;
        self.last_input = Instant::now();
        self.unfocused_since = None;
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
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.init_platform(frame);
        #[cfg(debug_assertions)]
        self.debug_autologin();
        self.drain();
        self.pump_tray(&ctx);
        self.check_auto_lock(&ctx);

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            // 点 X 不是退出，是收进托盘——退出走托盘菜单，避免手滑关掉后以为程序没了
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_to_tray(&ctx);
        }

        match self.screen {
            Screen::Setup => ui::setup::show(self, ui),
            Screen::Unlock => ui::unlock::show(self, ui),
            Screen::Gallery => {
                if self.viewer.is_some() {
                    ui::viewer::show(self, ui);
                } else if self.player.is_some() {
                    ui::player::show(self, ui);
                } else {
                    ui::gallery::show(self, ui);
                }
            }
        }

        self.toast_ui(&ctx);
    }

    fn on_exit(&mut self) {
        // 托盘图标随句柄一起移除，别在通知区留个点不动的图标
        self.tray = None;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockout_grows_then_caps() {
        // 前 4 次手抖不罚
        for f in 0..=FREE_ATTEMPTS {
            assert!(lockout_delay(f).is_none(), "第 {f} 次不该被罚");
        }
        assert_eq!(lockout_delay(5), Some(Duration::from_secs(1)));
        assert_eq!(lockout_delay(6), Some(Duration::from_secs(2)));
        assert_eq!(lockout_delay(7), Some(Duration::from_secs(4)));
        // 无限翻倍会被封顶拦住
        assert_eq!(lockout_delay(40), Some(MAX_LOCKOUT));
    }

    #[test]
    fn icon_pixels_look_like_an_icon() {
        let rgba = crate::win::icon_rgba(32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        let at = |x: usize, y: usize| {
            let i = (y * 32 + x) * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        // 玫瑰主体在中间：红通道明显压过绿通道（紫红花瓣）
        let center = at(16, 16);
        assert!(center[3] == 255, "中央应不透明，实际 {center:?}");
        assert!(center[0] > 40, "中央应是花瓣，实际 {center:?}");
        assert!(center[0] > center[1], "玫瑰应偏红/紫，红通道要压过绿");
        // 靠近左上角但仍在瓦片内的位置是黑底（就是移动端那个 #000000 背景）
        let corner_bg = at(3, 8);
        assert!(
            corner_bg[3] == 255 && corner_bg[0] < 30,
            "瓦片内的边角应是黑底，实际 {corner_bg:?}"
        );
        // 圆角之外要透明，否则标题栏里会出现一块硬的直角
        assert_eq!(at(0, 0)[3], 0, "圆角外应透明");
    }

    #[test]
    fn icon_scales_to_requested_size() {
        // 非预渲染档位（例如 DPI 缩放要的 40）也要给出正好 size×size 的像素
        for size in [20, 40, 96, 200] {
            assert_eq!(
                crate::win::icon_rgba(size).len(),
                (size * size * 4) as usize,
                "{size}px 尺寸不对"
            );
        }
    }
}
