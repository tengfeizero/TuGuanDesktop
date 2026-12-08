//! 后台任务：解密与解码都在工作线程做，主线程只负责上传纹理和画界面。

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use tg_core::{BlockReader, Decoded, ImportOutcome, MediaFolder, MediaMeta, Repository};

/// 解锁后的图库快照：条目 + 文件夹，一次跨线程搬过去。
#[derive(Clone, Default)]
pub struct Library {
    pub metas: Vec<MediaMeta>,
    pub folders: Vec<MediaFolder>,
}

pub enum Job {
    /// 缩略图解码完成
    Thumb { id: String, decoded: Decoded },
    /// 播放用的随机访问读取器就绪（解密已就位，磁盘上没有明文）。
    /// 视频要两条：一条给画面解码，一条给音轨。
    ReaderOpened {
        id: String,
        readers: std::result::Result<Vec<BlockReader>, String>,
    },
    /// 缩略图解码失败，别卡在「待解码」集合里
    ThumbFailed(String),
    /// 全图解码完成（查看器）
    Full { id: String, decoded: Decoded },
    /// 导入进度
    Progress {
        done: usize,
        total: usize,
        meta: Option<MediaMeta>,
    },
    /// 导入结束
    Imported(ImportOutcome),
    /// 解锁成功，附带图库列表
    Unlocked(Library),
    /// 首次初始化完成：把建好的（已解锁）仓库交回主线程
    Ready(Arc<Mutex<Repository>>, Library),
    /// 列表发生了变化（删除、改名、文件夹调整后）
    Refreshed(Library),
    /// 任何后台动作的失败信息
    Failed(String),
    /// 一条普通提示（例如「已导出」）
    Notice(String),
    /// 本机凭据（DPAPI）写入结果：`true` 表示已存好，`false` 附带失败原因
    LocalKeySaved(bool, Option<String>),
    /// 修改主密码的结果。失败时把原因留在对话框里，不走 toast。
    PasswordChanged(std::result::Result<(), String>),
}

pub type JobSender = Sender<Job>;

/// 起一个工作线程跑完就退出。结束时 `request_repaint`，让结果立刻上屏。
pub fn spawn<F>(ctx: egui::Context, f: F)
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name("tuguan-io".into())
        .spawn(move || {
            f();
            ctx.request_repaint();
        })
        .ok();
}

/// 让仓库的列表与文件夹变成可跨线程传递的快照。
pub fn snapshot(repo: &Repository) -> Library {
    Library {
        metas: repo.list().to_vec(),
        folders: repo.list_folders().to_vec(),
    }
}
