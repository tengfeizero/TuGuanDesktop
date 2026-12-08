use serde::{Deserialize, Serialize};

/// 一条记录的类型。旧图库的元数据里没有这个字段，反序列化时按图片处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    #[default]
    Image,
    Audio,
    Video,
}

impl MediaKind {
    /// 按扩展名判断。导入时以探测结果为准，这个只用于读旧数据与列表兜底。
    pub fn from_name(name: &str) -> Self {
        let ext = name
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "wma" | "aiff" => {
                Self::Audio
            }
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "3gp" | "ts" | "mpg" | "mpeg"
            | "wmv" => Self::Video,
            _ => Self::Image,
        }
    }

    pub fn is_image(self) -> bool {
        self == Self::Image
    }

    pub fn is_audio(self) -> bool {
        self == Self::Audio
    }

    pub fn is_video(self) -> bool {
        self == Self::Video
    }

    /// 界面上的中文名。
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "图片",
            Self::Audio => "音频",
            Self::Video => "视频",
        }
    }
}

/// 文件夹：同一类型（图片 / 音频 / 视频）下的虚拟归类。
/// 只改元数据里的归属关系，媒体本体文件不动。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MediaFolder {
    pub id: String,
    pub name: String,
    pub kind: MediaKind,
    /// 创建时间，Unix 毫秒
    #[serde(default)]
    pub created_at: i64,
}

/// 一条媒体记录。元数据整体加密存放，锁定状态下连文件名都读不到。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MediaMeta {
    pub id: String,
    pub name: String,
    pub size: u64,
    /// 导入时间，Unix 毫秒
    pub added_at: i64,
    /// 类型。缺失（旧数据）视为图片。
    #[serde(default)]
    pub kind: MediaKind,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// 音视频时长（毫秒）。图片为 0。
    #[serde(default)]
    pub duration_ms: u64,
    /// 所属文件夹。空表示还在「未归类」里等整理。
    #[serde(default)]
    pub folder_id: Option<String>,
}

/// 兼容旧名字，界面里还没改完的地方继续用。
pub type ImageMeta = MediaMeta;

impl MediaMeta {
    pub fn ratio(&self) -> f32 {
        if self.height == 0 {
            1.0
        } else {
            self.width as f32 / self.height as f32
        }
    }

    /// 例如 `2.4 MB · 12-05 15:06`，音视频前面多一段时长 `2.4 MB · 0:47 · 12-05 15:06`
    pub fn subtitle(&self) -> String {
        let size = if self.size >= 1024 * 1024 {
            format!("{:.1} MB", self.size as f64 / 1024.0 / 1024.0)
        } else {
            format!("{} KB", self.size / 1024)
        };
        if self.duration_ms > 0 {
            format!(
                "{size} · {} · {}",
                format_duration(self.duration_ms),
                time_format(self.added_at)
            )
        } else {
            format!("{size} · {}", time_format(self.added_at))
        }
    }
}

/// `3:07` / `1:02:33`
pub fn format_duration(ms: u64) -> String {
    let total = ms / 1000;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 本地时区的 `MM-dd HH:mm`。
fn time_format(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(ms).single() {
        Some(t) => t.format("%m-%d %H:%M").to_string(),
        None => "--".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_metadata_without_kind_reads_as_image() {
        // 上一版写出来的 JSON 没有 kind / duration_ms，必须能直接读
        let old = r#"{"id":"a","name":"a.jpg","size":10,"added_at":1,"width":4,"height":8}"#;
        let meta: MediaMeta = serde_json::from_str(old).unwrap();
        assert_eq!(meta.kind, MediaKind::Image);
        assert_eq!(meta.duration_ms, 0);
        // 日期是本地时区渲染的，CI 常跑 UTC，这里只卡「大小 · 时间」两段的结构，
        // 不卡具体钟点（01-01 00:00 与 01-01 08:00 都对）
        let sub = meta.subtitle();
        assert!(
            sub.starts_with("0 KB · ") && sub.len() > "0 KB · ".len(),
            "副标题结构不对：{sub}"
        );
    }

    #[test]
    fn kind_falls_back_to_extension() {
        assert_eq!(MediaKind::from_name("a.MP3"), MediaKind::Audio);
        assert_eq!(MediaKind::from_name("b.mp4"), MediaKind::Video);
        assert_eq!(MediaKind::from_name("c.png"), MediaKind::Image);
        assert_eq!(MediaKind::from_name("无扩展名"), MediaKind::Image);
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(3_400), "0:03");
        assert_eq!(format_duration(187_000), "3:07");
        assert_eq!(format_duration(3_753_000), "1:02:33");
    }
}
