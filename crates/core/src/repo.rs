//! 加密仓库：图片导入后立刻以 `TG01` 容器落盘，原图从磁盘删除。
//!
//! 目录布局（`root` 由调用方决定，例如 `%APPDATA%/TuGuan`）：
//!
//! ```text
//! root/
//! ├── keyring.json          # KEK 包裹的 DEK（明文 JSON，但里面的 DEK 是密文）
//! ├── metadata.json         # 图库元数据，整体 TG01 加密
//! ├── images/<id>.img       # 原图密文
//! └── thumbs/<id>.jpg       # 缩略图密文（内容其实是 JPEG）
//! ```

use crate::crypto::{self, KEY_LEN};
use crate::error::{Error, Result};
use crate::meta::ImageMeta;
use crate::vault::{now_ms, Vault};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

pub const IMAGES_DIR: &str = "images";
pub const THUMBS_DIR: &str = "thumbs";
pub const META_FILE: &str = "metadata.json";
/// 缩略图最长边。列表卡片在 2x 屏上约 200 逻辑点，留一倍余量。
pub const THUMB_MAX: u32 = 400;

/// 解码后的位图，直接可以交给 GPU 上传。
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct ImportOutcome {
    pub imported: usize,
    /// 源文件已成功删除（真正的「移动」语义）
    pub deleted: usize,
    /// 删不掉的原文件，需要用户自己处理
    pub not_deleted: Vec<String>,
    /// (文件名, 失败原因)
    pub failed: Vec<(String, String)>,
}

impl ImportOutcome {
    pub fn summary(&self) -> String {
        let mut s = format!("已导入 {} 张，删除原文件 {} 张", self.imported, self.deleted);
        if !self.not_deleted.is_empty() {
            s.push_str(&format!("；{} 张原文件未能删除", self.not_deleted.len()));
        }
        if !self.failed.is_empty() {
            s.push_str(&format!("；{} 张失败", self.failed.len()));
        }
        s
    }
}

pub struct Repository {
    root: PathBuf,
    vault: Vault,
    metas: Vec<ImageMeta>,
}

impl Repository {
    /// 图库根目录。`TUGUAN_HOME` 可覆盖（便携版、多库、测试都用得上）。
    pub fn root_of_default() -> PathBuf {
        if let Ok(dir) = std::env::var("TUGUAN_HOME") {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir);
            }
        }
        // 优先 %APPDATA%/TuGuan，取不到就退回家目录
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("TuGuan");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".tuguan");
        }
        PathBuf::from(".tuguan")
    }

    pub fn is_initialized(root: &Path) -> bool {
        Vault::exists(root)
    }

    /// 首次初始化：建密钥库 + 空元数据。
    pub fn init(root: &Path, password: &str) -> Result<Self> {
        if Self::is_initialized(root) {
            return Err(Error::AlreadyInitialized);
        }
        fs::create_dir_all(root.join(IMAGES_DIR))?;
        fs::create_dir_all(root.join(THUMBS_DIR))?;
        let vault = Vault::create(root, password)?;
        let mut repo = Self {
            root: root.to_path_buf(),
            vault,
            metas: Vec::new(),
        };
        repo.save_meta()?;
        Ok(repo)
    }

    pub fn open(root: &Path) -> Result<Self> {
        let vault = Vault::open(root)?;
        Ok(Self {
            root: root.to_path_buf(),
            vault,
            metas: Vec::new(),
        })
    }

    pub fn unlock(&mut self, password: &str) -> Result<()> {
        self.vault.unlock(password)?;
        self.metas = self.load_meta()?;
        Ok(())
    }

    /// 用外部保管的 DEK 直接解锁（本机免密）。
    ///
    /// 拿到的字节是否真是这把 DEK，由 `metadata.json` 的 GCM 校验回答：
    /// 解不开就把密钥扔掉并报 `WrongPassword`，绝不用可疑密钥继续往下写。
    pub fn unlock_with_dek(&mut self, dek: [u8; KEY_LEN]) -> Result<()> {
        self.vault.adopt_dek(dek);
        match self.load_meta() {
            Ok(metas) => {
                self.metas = metas;
                Ok(())
            }
            Err(e) => {
                self.vault.lock();
                Err(e)
            }
        }
    }

    /// 在锁内读 DEK，不把密钥拷到外面。用于「再包一份交给 DPAPI」这类一次性操作。
    pub fn with_dek<R>(&self, f: impl FnOnce(&[u8; KEY_LEN]) -> R) -> Result<R> {
        let dek = self.dek()?;
        Ok(f(dek))
    }

    /// 锁定：清 DEK、清内存里的文件名。
    pub fn lock(&mut self) {
        self.vault.lock();
        self.metas.clear();
    }

    pub fn is_unlocked(&self) -> bool {
        self.vault.is_unlocked()
    }

    pub fn list(&self) -> &[ImageMeta] {
        &self.metas
    }

    pub fn set_password(&mut self, old: &str, new: &str) -> Result<()> {
        self.vault.change_password(old, new)
    }

    pub fn has_password(&self) -> bool {
        true
    }

    fn dek(&self) -> Result<&[u8; KEY_LEN]> {
        self.vault.dek()
    }

    fn image_path(&self, id: &str) -> PathBuf {
        self.root.join(IMAGES_DIR).join(format!("{id}.img"))
    }

    fn thumb_path(&self, id: &str) -> PathBuf {
        self.root.join(THUMBS_DIR).join(format!("{id}.jpg"))
    }

    fn meta_path(&self) -> PathBuf {
        self.root.join(META_FILE)
    }

    fn load_meta(&self) -> Result<Vec<ImageMeta>> {
        let dek = self.dek()?;
        let path = self.meta_path();
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let plain = crypto::read_encrypted(dek, &path)?;
        let mut metas: Vec<ImageMeta> = serde_json::from_slice(&plain)?;
        metas.sort_by_key(|m| std::cmp::Reverse(m.added_at));
        Ok(metas)
    }

    fn save_meta(&mut self) -> Result<()> {
        let dek = self.dek()?;
        let plain = serde_json::to_vec(&self.metas)?;
        crypto::write_encrypted(dek, &self.meta_path(), &plain)?;
        Ok(())
    }

    // ---------- 导入 ----------

    /// 导入一批文件。`on_progress(已完成数, 总数, 刚导入的那条)` 在每张处理完后调用。
    pub fn import<F>(&mut self, paths: &[PathBuf], mut on_progress: F) -> Result<ImportOutcome>
    where
        F: FnMut(usize, usize, Option<&ImageMeta>),
    {
        self.dek()?;
        let total = paths.len();
        let mut out = ImportOutcome::default();

        for (i, path) in paths.iter().enumerate() {
            match self.import_one(path) {
                Ok(meta) => {
                    out.imported += 1;
                    // 「移动」语义：导入成功后原件必须消失，否则隐私就是假的
                    match fs::remove_file(path) {
                        Ok(_) => out.deleted += 1,
                        Err(_) => out.not_deleted.push(
                            path.file_name()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_default(),
                        ),
                    }
                    self.metas.insert(0, meta.clone());
                    on_progress(i + 1, total, Some(&meta));
                }
                Err(e) => {
                    out.failed.push((
                        path.file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default(),
                        e.to_string(),
                    ));
                    on_progress(i + 1, total, None);
                }
            }
        }

        if out.imported > 0 {
            self.save_meta()?;
        }
        Ok(out)
    }

    fn import_one(&mut self, path: &Path) -> Result<ImageMeta> {
        let bytes = fs::read(path)?;
        if bytes.is_empty() {
            return Err(Error::Other("文件内容为空".into()));
        }

        let format = image::guess_format(&bytes)
            .map_err(|e| Error::UnsupportedFormat(format!("{}（{e}）", path.display())))?;
        let (width, height) = image::ImageReader::with_format(Cursor::new(&bytes), format)
            .into_dimensions()
            .map_err(|e| Error::Decode(e.to_string()))?;

        let thumb_jpeg = make_thumbnail(&bytes)?;
        let id = crypto::random_hex(16)?;
        let dek = self.dek()?.to_owned();

        crypto::write_encrypted(&dek, &self.image_path(&id), &bytes)?;
        crypto::write_encrypted(&dek, &self.thumb_path(&id), &thumb_jpeg)?;

        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{id}.img"));

        Ok(ImageMeta {
            id,
            name,
            size: bytes.len() as u64,
            added_at: now_ms(),
            width,
            height,
        })
    }

    // ---------- 读取 ----------

    /// 读出缩略图 JPEG（已解密）。UI 线程外调用。
    pub fn load_thumb_bytes(&self, id: &str) -> Result<Vec<u8>> {
        let dek = self.dek()?;
        let path = self.thumb_path(id);
        if !path.is_file() {
            return Err(Error::NotFound);
        }
        Ok(crypto::read_encrypted(dek, &path)?)
    }

    /// 读出原图字节（已解密）。
    pub fn load_original_bytes(&self, id: &str) -> Result<Vec<u8>> {
        let dek = self.dek()?;
        let path = self.image_path(id);
        if !path.is_file() {
            return Err(Error::NotFound);
        }
        Ok(crypto::read_encrypted(dek, &path)?)
    }

    pub fn export(&self, id: &str, dest: &Path) -> Result<()> {
        let bytes = self.load_original_bytes(id)?;
        crypto::write_atomic(dest, &bytes)?;
        Ok(())
    }

    /// 删除一张图（密文 + 缩略图 + 元数据）。
    pub fn delete(&mut self, id: &str) -> Result<()> {
        let _ = fs::remove_file(self.image_path(id));
        let _ = fs::remove_file(self.thumb_path(id));
        self.metas.retain(|m| m.id != id);
        self.save_meta()
    }

    pub fn rename(&mut self, id: &str, new_name: &str) -> Result<()> {
        let name = new_name.trim();
        if name.is_empty() {
            return Err(Error::Other("名称不能为空".into()));
        }
        if let Some(m) = self.metas.iter_mut().find(|m| m.id == id) {
            m.name = name.to_string();
        } else {
            return Err(Error::NotFound);
        }
        self.save_meta()
    }

    pub fn reimport_check(&self) -> usize {
        self.metas.len()
    }
}

/// 把任意支持格式解码成 RGBA8888，供 UI 上传纹理。
pub fn decode_rgba(bytes: &[u8]) -> Result<Decoded> {
    let img = image::load_from_memory(bytes).map_err(|e| Error::Decode(e.to_string()))?;
    let rgba = img.to_rgba8();
    Ok(Decoded {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn make_thumbnail(bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(bytes).map_err(|e| Error::Decode(e.to_string()))?;
    // 超长截图按长边缩，避免缩略图本身就把内存吃光
    let thumb = img.thumbnail(THUMB_MAX, THUMB_MAX).to_rgb8();
    let mut out = Vec::with_capacity(32 * 1024);
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82);
    enc.encode(
        thumb.as_raw(),
        thumb.width(),
        thumb.height(),
        image::ExtendedColorType::Rgb8,
    )
    .map_err(|e| Error::Decode(e.to_string()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tuguan-test-{tag}-{}", now_ms()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn init_unlock_roundtrip() {
        let root = temp_root("roundtrip");
        let mut repo = Repository::init(&root, "password123").unwrap();
        assert!(repo.is_unlocked());

        let thumb = make_thumbnail(&sample_png()).unwrap();
        assert!(!thumb.is_empty());

        repo.lock();
        assert!(!repo.is_unlocked());
        let mut reopened = Repository::open(&root).unwrap();
        assert!(matches!(
            reopened.unlock("wrongpass"),
            Err(Error::WrongPassword)
        ));
        reopened.unlock("password123").unwrap();
        assert!(reopened.list().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_and_read_back() {
        let root = temp_root("import");
        let src = root.join("in").join("a.png");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, sample_png()).unwrap();

        let mut repo = Repository::init(&root, "password123").unwrap();
        let outcome = repo
            .import(std::slice::from_ref(&src), |_, _, _| {})
            .unwrap();
        assert_eq!(outcome.imported, 1);
        assert_eq!(outcome.deleted, 1);
        assert!(!src.exists(), "原文件应被删除");

        let meta = repo.list()[0].clone();
        let original = repo.load_original_bytes(&meta.id).unwrap();
        assert_eq!(original, sample_png());
        assert!(!repo.load_thumb_bytes(&meta.id).unwrap().is_empty());

        // 密文落盘，磁盘上不应出现 PNG 魔数
        let raw = fs::read(root.join(IMAGES_DIR).join(format!("{}.img", meta.id))).unwrap();
        assert_eq!(&raw[..4], &crypto::MAGIC);

        repo.rename(&meta.id, "新名字.jpg").unwrap();
        assert_eq!(repo.list()[0].name, "新名字.jpg");
        repo.delete(&meta.id).unwrap();
        assert!(repo.list().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    /// 外部保管的 DEK（本机免密）也要能解开，并且错密钥必须被 GCM 拦住。
    #[test]
    fn unlock_with_adopted_dek() {
        let root = temp_root("adopt");
        let src = root.join("in").join("c.png");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, sample_png()).unwrap();

        let mut repo = Repository::init(&root, "password123").unwrap();
        repo.import(std::slice::from_ref(&src), |_, _, _| {}).unwrap();
        let id = repo.list()[0].id.clone();
        let dek = repo.with_dek(|k| *k).unwrap();

        repo.lock();
        repo.unlock_with_dek(dek).unwrap();
        assert!(repo.is_unlocked());
        assert_eq!(repo.load_original_bytes(&id).unwrap(), sample_png());

        // 错的 DEK：metadata.json 解不开 → 必须报错且退回锁定状态
        repo.lock();
        assert!(repo.unlock_with_dek([7u8; KEY_LEN]).is_err());
        assert!(!repo.is_unlocked(), "密钥不可信时不能留在解锁状态");
        let _ = fs::remove_dir_all(&root);
    }

    /// 同一个实例：解锁 → 锁定 → 再解锁，图片仍然可读。覆盖界面上的「锁定」按钮路径。
    #[test]
    fn lock_then_unlock_same_instance() {
        let root = temp_root("relock");
        let src = root.join("in").join("b.png");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, sample_png()).unwrap();

        let mut repo = Repository::init(&root, "password123").unwrap();
        repo.import(std::slice::from_ref(&src), |_, _, _| {}).unwrap();
        let id = repo.list()[0].id.clone();

        repo.lock();
        assert!(!repo.is_unlocked());
        assert!(repo.list().is_empty(), "锁定后内存里不能留文件名");
        assert!(matches!(repo.load_original_bytes(&id), Err(Error::Locked)));

        repo.unlock("password123").unwrap();
        assert!(repo.is_unlocked());
        assert_eq!(repo.list().len(), 1);
        assert_eq!(repo.load_original_bytes(&id).unwrap(), sample_png());
        let _ = fs::remove_dir_all(&root);
    }

    /// 4x4 的红色 PNG，内联生成，避免测试依赖外部素材。
    fn sample_png() -> Vec<u8> {
        let img = image::RgbaImage::from_fn(4, 4, |_, _| image::Rgba([200, 30, 40, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }
}
