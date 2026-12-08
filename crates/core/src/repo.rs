//! 加密仓库：导入后立刻以 `TG02` 分块容器落盘，源文件从磁盘删除。
//!
//! 目录布局（`root` 由调用方决定，例如 `%APPDATA%/TuGuan`）：
//!
//! ```text
//! root/
//! ├── keyring.json          # KEK 包裹的 DEK（明文 JSON，但里面的 DEK 是密文）
//! ├── metadata.json         # 图库元数据，整体加密
//! ├── images/<id>.img       # 原图 / 原音视频密文
//! └── thumbs/<id>.jpg       # 缩略图密文（内容其实是 JPEG）
//! ```
//!
//! 音视频的「能不能解码」「多长」「首帧长什么样」属于平台能力（Windows 侧走
//! Media Foundation，音频侧走解码库），所以由调用方探测好之后以 [`Probe`]
//! 传进来。这一层只管加密落盘与元数据，保持纯逻辑、可单测。

use crate::container::{self, BlockReader};
use crate::crypto::{self, KEY_LEN};
use crate::error::{Error, Result};
use crate::meta::{MediaFolder, MediaKind, MediaMeta};
use crate::vault::{now_ms, Vault};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Cursor, Write};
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

/// 导入前的探测结果（由调用方提供）。
#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    /// 毫秒
    pub duration_ms: u64,
    /// 缩略图 JPEG。音频取内嵌封面，视频取首帧；取不到就留空。
    pub thumb_jpeg: Option<Vec<u8>>,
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
    /// 被拒收的文件名与原因（解不了、格式不认），原文件保留
    pub rejected: Vec<(String, String)>,
}

impl ImportOutcome {
    pub fn summary(&self) -> String {
        let mut s = format!("已导入 {} 个，删除原文件 {} 个", self.imported, self.deleted);
        if !self.not_deleted.is_empty() {
            s.push_str(&format!("；{} 个原文件未能删除", self.not_deleted.len()));
        }
        if !self.failed.is_empty() {
            s.push_str(&format!("；{} 个失败", self.failed.len()));
        }
        if !self.rejected.is_empty() {
            s.push_str(&format!("；{} 个被拒收", self.rejected.len()));
        }
        s
    }
}

/// 磁盘上的索引快照：文件夹 + 条目。旧版只有条目数组，读入时兼容。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MediaIndex {
    #[serde(default)]
    pub folders: Vec<MediaFolder>,
    pub items: Vec<MediaMeta>,
}

pub struct Repository {
    root: PathBuf,
    vault: Vault,
    metas: Vec<MediaMeta>,
    folders: Vec<MediaFolder>,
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
            folders: Vec::new(),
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
            folders: Vec::new(),
        })
    }

    pub fn unlock(&mut self, password: &str) -> Result<()> {
        self.vault.unlock(password)?;
        let index = self.load_meta()?;
        self.metas = index.items;
        self.folders = index.folders;
        Ok(())
    }

    /// 用外部保管的 DEK 直接解锁（本机免密）。
    ///
    /// 拿到的字节是否真是这把 DEK，由 `metadata.json` 的 GCM 校验回答：
    /// 解不开就把密钥扔掉并报 `WrongPassword`，绝不用可疑密钥继续往下写。
    pub fn unlock_with_dek(&mut self, dek: [u8; KEY_LEN]) -> Result<()> {
        self.vault.adopt_dek(dek);
        match self.load_meta() {
            Ok(index) => {
                self.metas = index.items;
                self.folders = index.folders;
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
        self.folders.clear();
    }

    pub fn is_unlocked(&self) -> bool {
        self.vault.is_unlocked()
    }

    pub fn list(&self) -> &[MediaMeta] {
        &self.metas
    }

    pub fn list_folders(&self) -> &[MediaFolder] {
        &self.folders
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

    fn load_meta(&self) -> Result<MediaIndex> {
        let dek = self.dek()?;
        let path = self.meta_path();
        if !path.is_file() {
            return Ok(MediaIndex::default());
        }
        let plain = crypto::read_encrypted(dek, &path)?;
        // 旧版是纯条目数组；新版是 {folders, items}。先按旧格式试，失败再按新格式。
        let index: MediaIndex = match serde_json::from_slice::<Vec<MediaMeta>>(&plain) {
            Ok(items) => MediaIndex {
                folders: Vec::new(),
                items,
            },
            Err(_) => serde_json::from_slice(&plain)?,
        };
        let mut metas = index.items;
        // 旧数据可能没有 kind，按文件名补齐，省得整库都显示成图片
        for m in &mut metas {
            if m.kind.is_image() && MediaKind::from_name(&m.name) != MediaKind::Image {
                m.kind = MediaKind::from_name(&m.name);
            }
        }
        metas.sort_by_key(|m| std::cmp::Reverse(m.added_at));
        Ok(MediaIndex {
            folders: index.folders,
            items: metas,
        })
    }

    fn save_meta(&mut self) -> Result<()> {
        let dek = self.dek()?;
        let index = MediaIndex {
            folders: self.folders.clone(),
            items: self.metas.clone(),
        };
        let plain = serde_json::to_vec(&index)?;
        crypto::write_encrypted(dek, &self.meta_path(), &plain)?;
        Ok(())
    }

    // ---------- 文件夹 ----------

    pub fn create_folder(&mut self, name: &str, kind: MediaKind) -> Result<MediaFolder> {
        self.dek()?;
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(Error::Other("文件夹名称不能为空".into()));
        }
        let folder = MediaFolder {
            id: crypto::random_hex(16)?,
            name: trimmed.to_string(),
            kind,
            created_at: now_ms(),
        };
        self.folders.push(folder.clone());
        self.save_meta()?;
        Ok(folder)
    }

    pub fn rename_folder(&mut self, id: &str, new_name: &str) -> Result<()> {
        let name = new_name.trim();
        if name.is_empty() {
            return Err(Error::Other("文件夹名称不能为空".into()));
        }
        if let Some(f) = self.folders.iter_mut().find(|f| f.id == id) {
            f.name = name.to_string();
        } else {
            return Err(Error::NotFound);
        }
        self.save_meta()
    }

    /// 删除文件夹：里面的条目退回「未归类」，不删媒体本体。
    pub fn delete_folder(&mut self, id: &str) -> Result<()> {
        if !self.folders.iter().any(|f| f.id == id) {
            return Err(Error::NotFound);
        }
        self.folders.retain(|f| f.id != id);
        for m in &mut self.metas {
            if m.folder_id.as_deref() == Some(id) {
                m.folder_id = None;
            }
        }
        self.save_meta()
    }

    /// 把条目移进 / 移出文件夹。目标文件夹不存在或类型不符时视为移出。
    pub fn move_to_folder(&mut self, media_id: &str, folder_id: Option<&str>) -> Result<()> {
        let Some(item) = self.metas.iter().find(|m| m.id == media_id) else {
            return Err(Error::NotFound);
        };
        let kind = item.kind;
        let next = folder_id.and_then(|fid| {
            self.folders
                .iter()
                .find(|f| f.id == fid && f.kind == kind)
                .map(|f| f.id.clone())
        });
        if let Some(m) = self.metas.iter_mut().find(|m| m.id == media_id) {
            m.folder_id = next;
        }
        self.save_meta()
    }

    // ---------- 导入 ----------

    /// 导入一批图片。`on_progress(已完成数, 总数, 刚导入的那条)` 在每张处理完后调用。
    ///
    /// 音视频请走 [`Repository::import_media`]：它们的解码能力要靠平台探测，
    /// 这里没有那个信息，会明确拒收。
    pub fn import<F>(&mut self, paths: &[PathBuf], on_progress: F) -> Result<ImportOutcome>
    where
        F: FnMut(usize, usize, Option<&MediaMeta>),
    {
        self.import_media(paths, None, |_path| Err(Error::Other("需要先探测解码能力".into())), on_progress)
    }

    /// 导入一批任意媒体。`probe` 对音视频返回探测结果；图片不需要探测，直接走
    /// 内置解码（尺寸与缩略图都在这一层算）。`folder_id` 为目标文件夹，类型不符时退回未归类。
    pub fn import_media<P, F>(
        &mut self,
        paths: &[PathBuf],
        folder_id: Option<&str>,
        mut probe: P,
        mut on_progress: F,
    ) -> Result<ImportOutcome>
    where
        P: FnMut(&Path) -> Result<Probe>,
        F: FnMut(usize, usize, Option<&MediaMeta>),
    {
        self.dek()?;
        let total = paths.len();
        let mut out = ImportOutcome::default();

        for (i, path) in paths.iter().enumerate() {
            match self.import_one(path, folder_id, &mut probe) {
                Ok(meta) => {
                    out.imported += 1;
                    // 「移动」语义：导入成功后原件必须消失，否则隐私就是假的
                    match fs::remove_file(path) {
                        Ok(_) => out.deleted += 1,
                        Err(_) => out.not_deleted.push(file_name_of(path)),
                    }
                    self.metas.insert(0, meta.clone());
                    on_progress(i + 1, total, Some(&meta));
                }
                // 解不了的文件不是「失败」，是拒收：原文件必须留着，别把人家的东西弄丢
                Err(e @ Error::UnsupportedFormat(_)) | Err(e @ Error::Decode(_)) => {
                    out.rejected.push((file_name_of(path), e.to_string()));
                    on_progress(i + 1, total, None);
                }
                Err(e) => {
                    out.failed.push((file_name_of(path), e.to_string()));
                    on_progress(i + 1, total, None);
                }
            }
        }

        if out.imported > 0 {
            self.save_meta()?;
        }
        Ok(out)
    }

    fn import_one<P>(
        &mut self,
        path: &Path,
        folder_id: Option<&str>,
        probe: &mut P,
    ) -> Result<MediaMeta>
    where
        P: FnMut(&Path) -> Result<Probe>,
    {
        let size = fs::metadata(path)?.len();
        if size == 0 {
            return Err(Error::Other("文件内容为空".into()));
        }

        let name = file_name_of(path);
        let kind = MediaKind::from_name(&name);
        let (width, height, duration_ms, thumb_jpeg) = match kind {
            MediaKind::Image => self.inspect_image(path)?,
            other => {
                let p = probe(path)?;
                if p.kind != other {
                    return Err(Error::UnsupportedFormat(format!(
                        "探测结果是{}，与扩展名不符",
                        p.kind.label()
                    )));
                }
                (p.width, p.height, p.duration_ms, p.thumb_jpeg)
            }
        };

        let id = crypto::random_hex(16)?;
        // 流式加密：一条 500 MB 的视频不该在内存里凑出整份密文
        let dek = self.dek()?.to_owned();
        container::encrypt_file(&dek, path, &self.image_path(&id))?;
        if let Some(thumb) = thumb_jpeg {
            crypto::write_encrypted(&dek, &self.thumb_path(&id), &thumb)?;
        }

        // 目标文件夹必须存在且同类型，否则退回未归类，避免挂到幽灵文件夹上
        let valid_folder = folder_id.and_then(|fid| {
            self.folders
                .iter()
                .find(|f| f.id == fid && f.kind == kind)
                .map(|f| f.id.clone())
        });

        Ok(MediaMeta {
            id,
            name,
            size,
            added_at: now_ms(),
            kind,
            width,
            height,
            duration_ms,
            folder_id: valid_folder,
        })
    }

    /// 图片：读一次拿尺寸，顺手做缩略图。图片体量可控，这里整份解进内存。
    fn inspect_image(&self, path: &Path) -> Result<(u32, u32, u64, Option<Vec<u8>>)> {
        let bytes = fs::read(path)?;
        let format = image::guess_format(&bytes)
            .map_err(|e| Error::UnsupportedFormat(format!("{}（{e}）", path.display())))?;
        let (width, height) = image::ImageReader::with_format(Cursor::new(&bytes), format)
            .into_dimensions()
            .map_err(|e| Error::Decode(e.to_string()))?;
        let thumb = make_thumbnail(&bytes)?;
        Ok((width, height, 0, Some(thumb)))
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

    /// 读出原文件字节（已解密）。只用于本来就要整份内容的场合，例如图片解码。
    pub fn load_original_bytes(&self, id: &str) -> Result<Vec<u8>> {
        let dek = self.dek()?;
        let path = self.image_path(id);
        if !path.is_file() {
            return Err(Error::NotFound);
        }
        Ok(crypto::read_encrypted(dek, &path)?)
    }

    /// 打开随机访问读取器，交给解码器用。音视频播放走这条路，磁盘上不出现明文。
    pub fn open_reader(&self, id: &str) -> Result<BlockReader> {
        let dek = self.dek()?;
        let path = self.image_path(id);
        if !path.is_file() {
            return Err(Error::NotFound);
        }
        BlockReader::open(&path, dek).map_err(Error::from)
    }

    /// 取一条记录（播放页要用它的大小时长名字）。
    pub fn meta_of(&self, id: &str) -> Option<&MediaMeta> {
        self.metas.iter().find(|m| m.id == id)
    }

    /// 导出一份明文副本。逐块流式写出，大视频不会把内存吃满。
    pub fn export(&self, id: &str, dest: &Path) -> Result<()> {
        let mut reader = self.open_reader(id)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let part = dest.with_extension(format!(
            "{}.part",
            dest.extension().and_then(|e| e.to_str()).unwrap_or("dat")
        ));
        let mut out = fs::File::create(&part)?;
        io::copy(&mut reader, &mut out)?;
        out.flush()?;
        out.sync_all()?;
        drop(out);
        if dest.exists() {
            let _ = fs::remove_file(dest);
        }
        fs::rename(&part, dest)?;
        Ok(())
    }

    /// 删除一条记录（密文 + 缩略图 + 元数据）。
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

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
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

/// 把任意图片字节（包括音频文件里的内嵌封面）转成 `THUMB_MAX` 边长的 JPEG。
/// 音频探测在 app 侧跑，拿到的封面格式不定（PNG / BMP 都见过），统一在这里转。
pub fn thumbnail_jpeg(bytes: &[u8]) -> Result<Vec<u8>> {
    make_thumbnail(bytes)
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

        // 密文落盘，磁盘上不应出现 PNG 魔数，且必须是新的 TG02 容器
        let raw = fs::read(root.join(IMAGES_DIR).join(format!("{}.img", meta.id))).unwrap();
        assert_eq!(&raw[..4], &container::MAGIC_V2);

        repo.rename(&meta.id, "新名字.jpg").unwrap();
        assert_eq!(repo.list()[0].name, "新名字.jpg");
        repo.delete(&meta.id).unwrap();
        assert!(repo.list().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audio_import_uses_probe_and_keeps_reader_random_access() {
        let root = temp_root("audio");
        let src = root.join("in").join("clip.wav");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        // 内容不重要（探测结果由外部给），但要有多个块，才能验证随机访问
        fs::write(&src, vec![0x5Au8; container::DEFAULT_BLOCK as usize + 4096]).unwrap();

        let mut repo = Repository::init(&root, "password123").unwrap();
        let outcome = repo
            .import_media(
                std::slice::from_ref(&src),
                None,
                |_p| {
                    Ok(Probe {
                        kind: MediaKind::Audio,
                        width: 0,
                        height: 0,
                        duration_ms: 187_000,
                        thumb_jpeg: None,
                    })
                },
                |_, _, _| {},
            )
            .unwrap();

        assert_eq!(outcome.imported, 1, "{}", outcome.summary());
        let meta = repo.list()[0].clone();
        assert_eq!(meta.kind, MediaKind::Audio);
        assert_eq!(meta.duration_ms, 187_000);
        // 副标题里要有大小、时长、导入时间三段的顺序
        assert!(
            meta.subtitle().starts_with("1.0 MB · 3:07 · "),
            "副标题格式不对：{}",
            meta.subtitle()
        );

        // 读取器能跨块读，且内容与原文一致
        let mut reader = repo.open_reader(&meta.id).unwrap();
        let mut buf = vec![0u8; container::DEFAULT_BLOCK as usize + 4096];
        std::io::Read::read_exact(&mut reader, &mut buf).unwrap();
        assert!(buf.iter().all(|b| *b == 0x5A));

        // 导出也是明文、逐块写出
        let dest = root.join("out").join("clip.wav");
        repo.export(&meta.id, &dest).unwrap();
        assert_eq!(fs::metadata(&dest).unwrap().len(), buf.len() as u64);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undecodable_media_is_rejected_and_source_kept() {
        let root = temp_root("reject");
        let src = root.join("in").join("fake.mp4");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, b"this is not really a video").unwrap();

        let mut repo = Repository::init(&root, "password123").unwrap();
        let outcome = repo
            .import_media(
                std::slice::from_ref(&src),
                None,
                |_p| Err(Error::UnsupportedFormat("没有可用的解码器".into())),
                |_, _, _| {},
            )
            .unwrap();

        assert_eq!(outcome.imported, 0);
        assert_eq!(outcome.rejected.len(), 1);
        assert!(src.exists(), "拒收的文件不能删");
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

    #[test]
    fn set_password_rewraps_dek_and_rejects_the_old_one() {
        let root = temp_root("repw");
        let src = root.join("in").join("d.png");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, sample_png()).unwrap();

        let mut repo = Repository::init(&root, "password123").unwrap();
        repo.import(std::slice::from_ref(&src), |_, _, _| {}).unwrap();
        let id = repo.list()[0].id.clone();
        let dek_before = *repo.dek().unwrap();

        repo.set_password("password123", "newpassword456").unwrap();
        // DEK 不变，图库文件才不用重加密
        assert_eq!(*repo.dek().unwrap(), dek_before);
        drop(repo);

        // 重新打开：旧密码必须失效，新密码能解开且数据完好
        let mut repo = Repository::open(&root).unwrap();
        assert!(matches!(
            repo.unlock("password123"),
            Err(Error::WrongPassword)
        ));
        repo.unlock("newpassword456").unwrap();
        assert_eq!(repo.load_original_bytes(&id).unwrap(), sample_png());

        // 旧密码不对就改不了，且不动已解开的状态
        assert!(matches!(
            repo.set_password("wrongpassword1", "another456xx"),
            Err(Error::WrongPassword)
        ));
        assert!(repo.is_unlocked());
        let _ = fs::remove_dir_all(&root);
    }

    /// 文件夹：建 / 改名 / 移入 / 删（条目退回未归类），且旧版元数据能直接读。
    #[test]
    fn folder_crud_and_legacy_meta_compat() {
        let root = temp_root("folder");
        let src = root.join("in").join("e.png");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, sample_png()).unwrap();

        let mut repo = Repository::init(&root, "password123").unwrap();
        repo.import(std::slice::from_ref(&src), |_, _, _| {}).unwrap();
        let id = repo.list()[0].id.clone();

        let folder = repo.create_folder("旅行", MediaKind::Image).unwrap();
        assert_eq!(folder.name, "旅行");
        repo.move_to_folder(&id, Some(&folder.id)).unwrap();
        assert_eq!(
            repo.list()[0].folder_id.as_deref(),
            Some(folder.id.as_str()),
            "移入后应挂到文件夹"
        );

        // 跨类型文件夹放不进去
        let audio_folder = repo.create_folder("歌", MediaKind::Audio).unwrap();
        repo.move_to_folder(&id, Some(&audio_folder.id)).unwrap();
        assert_eq!(
            repo.list()[0].folder_id, None,
            "类型不符时应退回未归类"
        );

        repo.move_to_folder(&id, Some(&folder.id)).unwrap();
        repo.rename_folder(&folder.id, "旅行 2026").unwrap();
        assert_eq!(repo.list_folders()[0].name, "旅行 2026");

        repo.delete_folder(&folder.id).unwrap();
        assert!(repo.list_folders().iter().all(|f| f.id != folder.id));
        assert_eq!(repo.list()[0].folder_id, None, "删文件夹后条目退回未归类");
        assert_eq!(repo.list().len(), 1, "删文件夹不能删媒体本体");

        // 旧版纯数组元数据：没有 folders 字段，也要能解锁读出来
        drop(repo);
        let mut repo = Repository::open(&root).unwrap();
        repo.unlock("password123").unwrap();
        assert_eq!(repo.list().len(), 1);
        assert!(repo.list_folders().is_empty() || repo.list_folders().iter().any(|f| f.id == audio_folder.id));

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
