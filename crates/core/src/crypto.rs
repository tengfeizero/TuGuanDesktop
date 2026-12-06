//! 旧版 `TG01` 容器：单个 IV + 整段 AES-256-GCM。
//!
//! ```text
//! offset 0   magic  "TG01"        4 bytes
//! offset 4   iv                    12 bytes
//! offset 16  ciphertext + tag       n + 16 bytes
//! ```
//!
//! 写入一律走 [`crate::container`] 的 `TG02` 分块格式——音视频要随机访问，
//! 整段 GCM 做不到。这里保留 `TG01` 的**读取**路径，老图库不用迁移。

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use std::fs;
use std::io::Write;
use std::path::Path;
use zeroize::Zeroizing;

pub const MAGIC: [u8; 4] = *b"TG01";
pub const IV_LEN: usize = 12;
pub const TAG_LEN: usize = 16;
pub const KEY_LEN: usize = 32;
pub const SALT_LEN: usize = 16;
pub const HEADER_LEN: usize = 4 + IV_LEN;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("随机数生成失败")]
    Rng,
    #[error("密钥长度非法")]
    Key,
    #[error("加解密失败")]
    Aead,
    #[error("不是有效的图管加密文件")]
    BadContainer,
    #[error("主密码错误，或文件已损坏")]
    Decrypt,
    #[error("密钥派生参数非法：{0}")]
    Params(String),
    #[error("数据太短")]
    TooShort,
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

/// 生成密码学安全随机字节。
pub fn random_bytes<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut buf = [0u8; N];
    getrandom_fill(&mut buf)?;
    Ok(buf)
}

fn getrandom_fill(buf: &mut [u8]) -> Result<(), CryptoError> {
    getrandom::fill(buf).map_err(|_| CryptoError::Rng)
}

pub fn random_hex(bytes: usize) -> Result<String, CryptoError> {
    let mut buf = vec![0u8; bytes];
    getrandom_fill(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{:02x}", b)).collect())
}

/// Argon2id 派生。`m_cost` 单位是 KiB。
pub fn derive_key(
    password: &str,
    salt: &[u8],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
    let params = Params::new(m_cost, t_cost, p_cost, Some(KEY_LEN))
        .map_err(|e| CryptoError::Params(e.to_string()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    argon
        .hash_password_into(password.as_bytes(), salt, out.as_mut())
        .map_err(|e| CryptoError::Params(e.to_string()))?;
    Ok(out)
}

fn cipher_for(key: &[u8]) -> Result<Aes256Gcm, CryptoError> {
    Aes256Gcm::new_from_slice(key).map_err(|_| CryptoError::Key)
}

/// 加密成 `TG01` 容器。
pub fn encrypt(key: &[u8], plain: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let iv: [u8; IV_LEN] = random_bytes()?;
    let cipher = cipher_for(key)?;
    let nonce = Nonce::from(iv);
    let ct = cipher
        .encrypt(&nonce, plain)
        .map_err(|_| CryptoError::Aead)?;
    let mut out = Vec::with_capacity(HEADER_LEN + ct.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// 解密 `TG01` 容器。
pub fn decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if data.len() < HEADER_LEN + TAG_LEN {
        return Err(CryptoError::TooShort);
    }
    if data[..4] != MAGIC {
        return Err(CryptoError::BadContainer);
    }
    let mut iv = [0u8; IV_LEN];
    iv.copy_from_slice(&data[4..HEADER_LEN]);
    let cipher = cipher_for(key)?;
    let nonce = Nonce::from(iv);
    cipher
        .decrypt(&nonce, &data[HEADER_LEN..])
        .map_err(|_| CryptoError::Decrypt)
}

/// 判断文件是否是图管加密容器（`TG01` / `TG02` 都算，只看魔数，不解密）。
pub fn is_container(path: &Path) -> bool {
    match fs::File::open(path) {
        Ok(mut f) => {
            use std::io::Read;
            let mut head = [0u8; 4];
            f.read_exact(&mut head).is_ok()
                && (head == MAGIC || head == crate::container::MAGIC_V2)
        }
        Err(_) => false,
    }
}

/// 原子写：先写 `.part`，fsync 后改名，避免断电留下半个文件。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = path.with_extension(format!(
        "{}.part",
        path.extension().and_then(|e| e.to_str()).unwrap_or("dat")
    ));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
    }
    // Windows 上 rename 到已存在文件会失败，先删目标
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// 读取并解密整个加密文件（两种容器都认）。
pub fn read_encrypted(key: &[u8], path: &Path) -> Result<Vec<u8>, CryptoError> {
    let raw = fs::read(path)?;
    if raw.len() >= 4 && raw[..4] == crate::container::MAGIC_V2 {
        return crate::container::open_all(key, path);
    }
    decrypt(key, &raw)
}

/// 加密后原子写入目标路径（写成 `TG02` 分块格式）。
pub fn write_encrypted(key: &[u8], path: &Path, plain: &[u8]) -> Result<(), CryptoError> {
    let sealed = crate::container::seal_bytes(key, plain)?;
    write_atomic(path, &sealed)?;
    Ok(())
}
