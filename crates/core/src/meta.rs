use serde::{Deserialize, Serialize};

/// 一条图片记录。元数据整体加密存放，锁定状态下连文件名都读不到。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageMeta {
    pub id: String,
    pub name: String,
    pub size: u64,
    /// 导入时间，Unix 毫秒
    pub added_at: i64,
    pub width: u32,
    pub height: u32,
}

impl ImageMeta {
    pub fn ratio(&self) -> f32 {
        if self.height == 0 {
            1.0
        } else {
            self.width as f32 / self.height as f32
        }
    }

    /// 例如 `2.4 MB · 12-05 15:06`
    pub fn subtitle(&self) -> String {
        let size = if self.size >= 1024 * 1024 {
            format!("{:.1} MB", self.size as f64 / 1024.0 / 1024.0)
        } else {
            format!("{} KB", self.size / 1024)
        };
        format!("{size} · {}", time_format(self.added_at))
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
