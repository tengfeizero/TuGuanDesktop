use crate::crypto::CryptoError;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Crypto(#[from] CryptoError),

    #[error("尚未解锁")]
    Locked,

    #[error("主密码错误")]
    WrongPassword,

    #[error("主密码至少 8 位")]
    PasswordTooShort,

    #[error("尚未设置主密码")]
    NotInitialized,

    #[error("已初始化")]
    AlreadyInitialized,

    #[error("找不到这张图片")]
    NotFound,

    #[error("不支持的图片格式：{0}")]
    UnsupportedFormat(String),

    #[error("读取失败：{0}")]
    Io(#[from] std::io::Error),

    #[error("元数据损坏：{0}")]
    Json(#[from] serde_json::Error),

    #[error("解码失败：{0}")]
    Decode(String),

    #[error("{0}")]
    Other(String),
}
