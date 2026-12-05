//! 密钥库（信封加密的上半层）。
//!
//! * `KEK`（密钥加密密钥）：由主密码经 Argon2id 派生，**只活在内存里**，从不落盘。
//! * `DEK`（数据密钥）：32 字节随机数，负责所有图片文件的 AES-256-GCM。
//!   `DEK` 被 `KEK` 包裹后存进 `keyring.json`，只有解锁时才展开。
//!
//! 这样改密码只需要重新包裹 32 字节的 DEK，不用重加密整个图库。

use crate::crypto::{self, CryptoError, KEY_LEN, SALT_LEN};
use crate::error::{Error, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// Argon2id 参数。64 MiB / 3 轮是「离线爆破很贵、桌面解锁 0.3 秒」的平衡点。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct KdfConfig {
    /// 内存开销，单位 KiB
    pub m_cost: u32,
    /// 迭代轮数
    pub t_cost: u32,
    /// 并行度
    pub p_cost: u32,
}

impl Default for KdfConfig {
    fn default() -> Self {
        Self {
            m_cost: 65536,
            t_cost: 3,
            p_cost: 1,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct KeyringFile {
    version: u32,
    kdf: KdfConfig,
    /// base64，16 字节
    salt: String,
    /// base64，`TG01`(DEK)
    wrapped_dek: String,
    created_at: i64,
}

pub const KEYRING_FILE: &str = "keyring.json";
/// 本机凭据文件（内容由平台侧决定：Windows 上是 DPAPI 密文块）。
pub const LOCAL_KEY_FILE: &str = "local-key.bin";
pub const MIN_PASSWORD_LEN: usize = 8;

/// 本机凭据文件路径。它和 `keyring.json` 放在一起，但**不含任何可离线解开的密钥**。
pub fn local_key_path(root: &Path) -> PathBuf {
    root.join(LOCAL_KEY_FILE)
}

pub fn has_local_key(root: &Path) -> bool {
    local_key_path(root).is_file()
}

/// 写入（或覆盖）本机凭据。内容必须已经是平台加密后的密文块。
pub fn save_local_key(root: &Path, blob: &[u8]) -> Result<()> {
    fs::create_dir_all(root)?;
    crypto::write_atomic(&local_key_path(root), blob)?;
    Ok(())
}

pub fn load_local_key(root: &Path) -> Option<Vec<u8>> {
    fs::read(local_key_path(root)).ok()
}

pub fn clear_local_key(root: &Path) -> Result<()> {
    match fs::remove_file(local_key_path(root)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub struct Vault {
    path: PathBuf,
    kdf: KdfConfig,
    salt: Vec<u8>,
    wrapped_dek: Vec<u8>,
    /// 解锁后才存在；drop 时由 Zeroizing 逐字节清零。
    dek: Option<Zeroizing<[u8; KEY_LEN]>>,
}

impl Vault {
    pub fn keyring_path(root: &Path) -> PathBuf {
        root.join(KEYRING_FILE)
    }

    pub fn exists(root: &Path) -> bool {
        Self::keyring_path(root).is_file()
    }

    /// 首次初始化：随机生成 DEK，用主密码派生的 KEK 包裹后落盘。
    pub fn create(root: &Path, password: &str) -> Result<Self> {
        if password.chars().count() < MIN_PASSWORD_LEN {
            return Err(Error::PasswordTooShort);
        }
        let kdf = KdfConfig::default();
        let salt = crypto::random_bytes::<SALT_LEN>()?;
        let dek = Zeroizing::new(crypto::random_bytes::<KEY_LEN>()?);

        let kek = crypto::derive_key(password, &salt, kdf.m_cost, kdf.t_cost, kdf.p_cost)?;
        let wrapped = crypto::encrypt(kek.as_ref(), dek.as_ref())?;

        let file = KeyringFile {
            version: 1,
            kdf,
            salt: B64.encode(salt),
            wrapped_dek: B64.encode(&wrapped),
            created_at: now_ms(),
        };
        fs::create_dir_all(root)?;
        crypto::write_atomic(&Self::keyring_path(root), &serde_json::to_vec_pretty(&file)?)?;

        Ok(Self {
            path: Self::keyring_path(root),
            kdf,
            salt: salt.to_vec(),
            wrapped_dek: wrapped,
            dek: Some(dek),
        })
    }

    /// 打开已有密钥库（此时仍是锁定状态）。
    pub fn open(root: &Path) -> Result<Self> {
        let path = Self::keyring_path(root);
        if !path.is_file() {
            return Err(Error::NotInitialized);
        }
        let raw = fs::read(&path)?;
        let file: KeyringFile = serde_json::from_slice(&raw)?;
        let salt = B64
            .decode(&file.salt)
            .map_err(|e| Error::Other(format!("salt 损坏：{e}")))?;
        let wrapped = B64
            .decode(&file.wrapped_dek)
            .map_err(|e| Error::Other(format!("密钥包裹损坏：{e}")))?;
        Ok(Self {
            path,
            kdf: file.kdf,
            salt,
            wrapped_dek: wrapped,
            dek: None,
        })
    }

    /// 用主密码解开 DEK。密码错误会走完整个 Argon2 计算，因此这里天然抗时序侧信道。
    pub fn unlock(&mut self, password: &str) -> Result<()> {
        let kek = crypto::derive_key(
            password,
            &self.salt,
            self.kdf.m_cost,
            self.kdf.t_cost,
            self.kdf.p_cost,
        )?;
        let raw = crypto::decrypt(kek.as_ref(), &self.wrapped_dek).map_err(|e| match e {
            CryptoError::Decrypt => Error::WrongPassword,
            other => Error::Crypto(other),
        })?;
        if raw.len() != KEY_LEN {
            return Err(Error::Other("密钥长度异常".into()));
        }
        let mut dek = Zeroizing::new([0u8; KEY_LEN]);
        dek.copy_from_slice(&raw);
        self.dek = Some(dek);
        Ok(())
    }

    /// 锁定：把内存里的 DEK 清零。
    pub fn lock(&mut self) {
        if let Some(mut dek) = self.dek.take() {
            use zeroize::Zeroize;
            dek.zeroize();
        }
    }

    pub fn is_unlocked(&self) -> bool {
        self.dek.is_some()
    }

    pub fn dek(&self) -> Result<&[u8; KEY_LEN]> {
        match &self.dek {
            Some(d) => Ok(&**d),
            None => Err(Error::Locked),
        }
    }

    /// 直接把一把现成的 DEK 装进来，不校验密码。
    ///
    /// 只给「本机凭据」这类外部保管方案用（DPAPI 解出来的字节），
    /// 是否真的是这把 DEK 由后续解密 `metadata.json` 时的 GCM 校验负责——
    /// 密钥不对就解不开，不会悄悄用错密钥写坏数据。
    pub fn adopt_dek(&mut self, dek: [u8; KEY_LEN]) {
        self.dek = Some(Zeroizing::new(dek));
    }

    /// 改密码：验证旧密码 → 用新 salt 重新派生 KEK → 只重新包裹 DEK。
    pub fn change_password(&mut self, old: &str, new: &str) -> Result<()> {
        if new.chars().count() < MIN_PASSWORD_LEN {
            return Err(Error::PasswordTooShort);
        }
        self.unlock(old)?;
        let dek = self.dek.as_ref().ok_or(Error::Locked)?.clone();

        let salt = crypto::random_bytes::<SALT_LEN>()?;
        let kek = crypto::derive_key(new, &salt, self.kdf.m_cost, self.kdf.t_cost, self.kdf.p_cost)?;
        let wrapped = crypto::encrypt(kek.as_ref(), dek.as_ref())?;

        let file = KeyringFile {
            version: 1,
            kdf: self.kdf,
            salt: B64.encode(salt),
            wrapped_dek: B64.encode(&wrapped),
            created_at: now_ms(),
        };
        crypto::write_atomic(&self.path, &serde_json::to_vec_pretty(&file)?)?;
        self.salt = salt.to_vec();
        self.wrapped_dek = wrapped;
        Ok(())
    }
}

pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
