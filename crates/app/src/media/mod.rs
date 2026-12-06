//! 媒体探测与播放：把「能不能播」和「怎么播」从界面里拿出来。
//!
//! 图片不需要这一层——`image` crate 是纯 Rust 的，core 自己就能解码。
//! 音视频要用平台能力：音频走 symphonia，视频走 Windows Media Foundation。

pub mod audio;
pub mod video;

use std::path::Path;
use tg_core::{Error, MediaKind, Probe, Result};

/// 导入前的体检。`kind` 由扩展名给出，探测结果必须与它一致。
pub fn probe(path: &Path, kind: MediaKind) -> Result<Probe> {
    match kind {
        MediaKind::Audio => audio::probe(path),
        MediaKind::Video => video::probe(path),
        MediaKind::Image => Err(Error::Other("图片由 core 自己解码，不走这里".into())),
    }
}
