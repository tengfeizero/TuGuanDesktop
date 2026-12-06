//! `TG02` 分块加密容器，与移动端二进制兼容。
//!
//! 旧的 `TG01`（[`crate::crypto`] 里的格式）是「单个 IV + 整段 GCM + 末尾单个
//! tag」：想校验就得从头解到尾，于是播放器只有两条路——整包解密进内存（一条
//! 500 MB 视频直接 OOM），或者把明文写到磁盘（就地毁掉整个产品的前提）。
//!
//! 这里把明文切成定长块，每块自带 IV 与 tag：
//!
//! - **可按位置解密**：`块号 = 明文偏移 / blockSize`，第 N 块的密文偏移是固定
//!   算式，不需要索引表；
//! - **可只解一块**：播放器要 64 KB 就只解那一块（1 MiB），内存占用恒定；
//! - **篡改可定位**：改动一块只让那一块的 tag 失败，不是整文件报废。
//!
//! ```text
//! 偏移 0   4B   魔数 "TG02"
//! 偏移 4   4B   块大小（字节，大端）
//! 偏移 8   8B   明文总长度
//! 偏移 16  8B   nonce 前缀（随机，整个文件只取一次）
//! 偏移 24      第 0 块密文（块明文长度 + 16B tag）
//! ...          第 1 块、第 2 块……
//! ```
//!
//! 每块 IV = `nonce 前缀(8B) || 块序号(4B)`。前缀只随机一次，块序号保证同一前缀
//! 下 IV 不重复；反过来，块被调换位置也会因为 IV 不匹配而校验失败。头部是明文
//! （只有长度和一个随机前缀，不含密钥材料），所以判断格式、算偏移都不必先解密。

use crate::crypto::{random_bytes, CryptoError, KEY_LEN, TAG_LEN};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// `TG02` 魔数。
pub const MAGIC_V2: [u8; 4] = *b"TG02";
/// 头部长度：魔数 4 + 块大小 4 + 明文总长 8 + nonce 前缀 8。
pub const HEADER_LEN: usize = 24;
/// 默认块大小。1 MiB 在「seek 粒度」与「单块解密耗时」之间取平衡。
pub const DEFAULT_BLOCK: u32 = 1 << 20;
/// 块大小的合法区间。太小会让 seek 变慢，太大又会吃掉一次随机访问的内存。
const MIN_BLOCK: u32 = 4096;
const MAX_BLOCK: u32 = 8 << 20;
const NONCE_PREFIX_LEN: usize = 8;
/// 明文长度上限。
///
/// 移动端用 32 位整数记长度与块号，超过 2 GiB 的文件它读不了；这里跟着卡死，
/// 保证桌面端写出来的东西手机一定能开。
pub const MAX_PLAIN_LEN: u64 = i32::MAX as u64;
/// 随机访问缓存几块。4 块 = 4 MiB，与文件大小无关。
const CACHE_BLOCKS: usize = 4;

/// 解析后的头部。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub block_size: u32,
    pub plain_len: u64,
    pub nonce_prefix: [u8; NONCE_PREFIX_LEN],
}

impl Header {
    /// 块数。空文件没有块。
    pub fn block_count(&self) -> u64 {
        if self.plain_len == 0 {
            0
        } else {
            (self.plain_len - 1) / self.block_size as u64 + 1
        }
    }

    /// 第 `block` 块在密文文件里的起始偏移。
    pub fn body_offset(&self, block: u64) -> u64 {
        HEADER_LEN as u64 + block * (self.block_size as u64 + TAG_LEN as u64)
    }

    /// 第 `block` 块的明文长度（末尾块可能不满一整块）。
    pub fn plain_size_of(&self, block: u64) -> u32 {
        let start = block.saturating_mul(self.block_size as u64);
        let rest = self.plain_len.saturating_sub(start);
        rest.min(self.block_size as u64) as u32
    }

    /// 第 `block` 块的 GCM IV。
    pub fn iv_of(&self, block: u64) -> [u8; 12] {
        let mut iv = [0u8; 12];
        iv[..NONCE_PREFIX_LEN].copy_from_slice(&self.nonce_prefix);
        iv[NONCE_PREFIX_LEN..].copy_from_slice(&(block as u32).to_be_bytes());
        iv
    }

    /// 按头部算出来的整份密文长度。
    pub fn file_len(&self) -> u64 {
        let n = self.block_count();
        if n == 0 {
            return HEADER_LEN as u64;
        }
        let last = n - 1;
        HEADER_LEN as u64
            + last * (self.block_size as u64 + TAG_LEN as u64)
            + self.plain_size_of(last) as u64
            + TAG_LEN as u64
    }

    /// 序列化成 24 字节头。
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut buf = [0u8; HEADER_LEN];
        buf[..4].copy_from_slice(&MAGIC_V2);
        buf[4..8].copy_from_slice(&self.block_size.to_be_bytes());
        buf[8..16].copy_from_slice(&self.plain_len.to_be_bytes());
        buf[16..24].copy_from_slice(&self.nonce_prefix);
        buf
    }
}

/// 校验并解析头部。
///
/// 头部是明文、攻击者可改，所以每个字段都要先落在合理范围，再要求「按头部算出
/// 的文件长度」与磁盘上的实际长度完全相等——否则会读到一半才发现缺块。
pub fn parse_header(buf: &[u8], file_len: u64) -> Option<Header> {
    if buf.len() < HEADER_LEN || buf[..4] != MAGIC_V2 {
        return None;
    }
    let block_size = u32::from_be_bytes(buf[4..8].try_into().ok()?);
    if !(MIN_BLOCK..=MAX_BLOCK).contains(&block_size) {
        return None;
    }
    let plain_len = u64::from_be_bytes(buf[8..16].try_into().ok()?);
    if plain_len > MAX_PLAIN_LEN {
        return None;
    }
    let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
    nonce_prefix.copy_from_slice(&buf[16..24]);

    let header = Header {
        block_size,
        plain_len,
        nonce_prefix,
    };
    if header.file_len() != file_len {
        return None;
    }
    Some(header)
}

/// 读文件头；不是 `TG02`、或头部不自洽时返回 `None`。
pub fn header_of(path: &Path) -> Option<Header> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < HEADER_LEN as u64 {
        return None;
    }
    let mut buf = [0u8; HEADER_LEN];
    f.read_exact(&mut buf).ok()?;
    parse_header(&buf, len)
}

fn cipher_for(key: &[u8]) -> Result<Aes256Gcm, CryptoError> {
    Aes256Gcm::new_from_slice(key).map_err(|_| CryptoError::Key)
}

fn new_header(plain_len: u64) -> Result<Header, CryptoError> {
    if plain_len > MAX_PLAIN_LEN {
        return Err(CryptoError::Params(format!(
            "文件超过 {} GiB，移动端读不了",
            MAX_PLAIN_LEN / 1024 / 1024 / 1024
        )));
    }
    Ok(Header {
        block_size: DEFAULT_BLOCK,
        plain_len,
        nonce_prefix: random_bytes::<NONCE_PREFIX_LEN>()?,
    })
}

/// 把一小段明文装箱成 `TG02`（缩略图、元数据这类小文件走这条路）。
pub fn seal_bytes(key: &[u8], plain: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let header = new_header(plain.len() as u64)?;
    let cipher = cipher_for(key)?;
    let mut out = Vec::with_capacity(header.file_len() as usize);
    out.extend_from_slice(&header.to_bytes());
    for block in 0..header.block_count() {
        let start = block as usize * header.block_size as usize;
        let end = (start + header.plain_size_of(block) as usize).min(plain.len());
        let nonce = Nonce::from(header.iv_of(block));
        let ct = cipher
            .encrypt(&nonce, &plain[start..end])
            .map_err(|_| CryptoError::Aead)?;
        out.extend_from_slice(&ct);
    }
    Ok(out)
}

/// 流式加密：`src` 里的明文逐块加密写进 `dst`，全程不在内存里凑整份文件。
///
/// 先写 24 字节占位头，再逐块追加，最后回填头部并 `sync_all`；中途断电只会留下
/// 一份 `.part`，不会让目标文件变成半成品。
pub fn encrypt_file(key: &[u8], src: &Path, dst: &Path) -> Result<Header, CryptoError> {
    let plain_len = fs::metadata(src)?.len();
    let header = new_header(plain_len)?;
    let cipher = cipher_for(key)?;

    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = part_path(dst);
    let mut out = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&part)?;
    out.write_all(&[0u8; HEADER_LEN])?;

    let mut input = File::open(src)?;
    let mut buf = vec![0u8; header.block_size as usize];
    for block in 0..header.block_count() {
        let want = header.plain_size_of(block) as usize;
        input.read_exact(&mut buf[..want])?;
        let nonce = Nonce::from(header.iv_of(block));
        let ct = cipher
            .encrypt(&nonce, &buf[..want])
            .map_err(|_| CryptoError::Aead)?;
        out.write_all(&ct)?;
    }
    out.flush()?;
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&header.to_bytes())?;
    out.sync_all()?;
    drop(out);

    replace_file(&part, dst)?;
    Ok(header)
}

/// 整体解密。只用于小文件与「本来就要整份内容」的场合（元数据、缩略图、导出）。
/// 大文件请用 [`BlockReader`]。
pub fn open_all(key: &[u8], path: &Path) -> Result<Vec<u8>, CryptoError> {
    let header = header_of(path).ok_or(CryptoError::BadContainer)?;
    let capacity = header.plain_len as usize;
    let mut reader = BlockReader::open_keyed(path, key.to_vec(), header)?;
    let mut out = Vec::with_capacity(capacity);
    reader.read_to_end(&mut out)?;
    Ok(out)
}

fn part_path(dst: &Path) -> PathBuf {
    let ext = dst
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("dat")
        .to_owned();
    dst.with_extension(format!("{ext}.part"))
}

fn replace_file(part: &Path, dst: &Path) -> io::Result<()> {
    // Windows 上 rename 到已存在的问题文件会失败，先删目标
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(part, dst)
}

/// 随机访问读取器：给解码器一个「普通文件」的假象，底层按块解密。
///
/// 这是移动端 `MediaDataSource` 的对应物。Rust 的解码器只要 `Read + Seek`，
/// 所以这里比 Android 那边还省事——不必自己处理「单次不跨块」的契约，
/// [`Read`] 实现会把跨块请求自动拆开。
pub struct BlockReader {
    file: File,
    key: Zeroizing<Vec<u8>>,
    header: Header,
    /// MRU 顺序：第 0 个是最近用过的
    cache: Vec<(u64, Vec<u8>)>,
    pos: u64,
}

impl BlockReader {
    /// 用文件路径打开（内部自己开文件句柄）。
    pub fn open(path: &Path, key: &[u8]) -> Result<Self, CryptoError> {
        let header = header_of(path).ok_or(CryptoError::BadContainer)?;
        Self::open_keyed(path, key.to_vec(), header)
    }

    /// 已经知道头部时直接开，少读一次 24 字节。
    pub fn open_keyed(path: &Path, key: Vec<u8>, header: Header) -> Result<Self, CryptoError> {
        if key.len() != KEY_LEN {
            return Err(CryptoError::Key);
        }
        Ok(Self {
            file: File::open(path)?,
            key: Zeroizing::new(key),
            header,
            cache: Vec::with_capacity(CACHE_BLOCKS),
            pos: 0,
        })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn len(&self) -> u64 {
        self.header.plain_len
    }

    pub fn is_empty(&self) -> bool {
        self.header.plain_len == 0
    }

    /// 把某块挪到 MRU 位置；不在缓存里就解密一块放进去。
    fn touch(&mut self, block: u64) -> io::Result<()> {
        if let Some(idx) = self.cache.iter().position(|(b, _)| *b == block) {
            if idx > 0 {
                let hit = self.cache.remove(idx);
                self.cache.insert(0, hit);
            }
            return Ok(());
        }
        let plain = self.decrypt_block(block)?;
        self.cache.insert(0, (block, plain));
        self.cache.truncate(CACHE_BLOCKS);
        Ok(())
    }

    fn decrypt_block(&mut self, block: u64) -> io::Result<Vec<u8>> {
        let header = &self.header;
        let plain_size = header.plain_size_of(block) as usize;
        let mut ct = vec![0u8; plain_size + TAG_LEN];
        self.file.seek(SeekFrom::Start(header.body_offset(block)))?;
        self.file.read_exact(&mut ct)?;

        let cipher = Aes256Gcm::new_from_slice(&self.key)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "密钥长度非法"))?;
        let nonce = Nonce::from(header.iv_of(block));
        cipher.decrypt(&nonce, ct.as_slice()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "分块校验失败（文件被改动过）")
        })
    }
}

impl Read for BlockReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.header.plain_len {
            return Ok(0);
        }
        let bs = self.header.block_size as u64;
        let block = self.pos / bs;
        let within = (self.pos % bs) as usize;
        self.touch(block)?;

        // touch 之后这一块必然在缓存里
        let plain = self
            .cache
            .iter()
            .find(|(b, _)| *b == block)
            .map(|(_, data)| data)
            .ok_or_else(|| io::Error::other("缓存丢失"))?;
        let n = plain
            .len()
            .saturating_sub(within)
            .min(out.len());
        out[..n].copy_from_slice(&plain[within..within + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for BlockReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(n) => self.header.plain_len as i128 + n as i128,
            SeekFrom::Current(n) => self.pos as i128 + n as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek 到负偏移",
            ));
        }
        // 越过末尾是允许的（Read 会返回 0），与普通文件语义一致
        self.pos = target as u64;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Vec<u8> {
        vec![7u8; KEY_LEN]
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tuguan-container-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 2.5 块，正好让最后一块不满
    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn roundtrip(dir: &Path, plain: &[u8]) -> (PathBuf, Header) {
        let src = dir.join("src.bin");
        let dst = dir.join("dst.img");
        fs::write(&src, plain).unwrap();
        let header = encrypt_file(&key(), &src, &dst).unwrap();
        (dst, header)
    }

    #[test]
    fn roundtrip_across_blocks() {
        let dir = temp_dir("roundtrip");
        let plain = sample(DEFAULT_BLOCK as usize * 2 + 1234);
        let (path, header) = roundtrip(&dir, &plain);

        assert_eq!(header.block_count(), 3);
        let mut reader = BlockReader::open(&path, &key()).unwrap();
        let mut back = Vec::new();
        reader.read_to_end(&mut back).unwrap();
        assert_eq!(back, plain);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_single_block_can_be_read_alone() {
        let dir = temp_dir("single");
        let plain = sample(DEFAULT_BLOCK as usize * 3);
        let (path, _) = roundtrip(&dir, &plain);

        // 直接跳到第 2 块，前面一块都不解
        let mut reader = BlockReader::open(&path, &key()).unwrap();
        let mid = DEFAULT_BLOCK as usize * 2 + 100;
        reader.seek(SeekFrom::Start(mid as u64)).unwrap();
        let mut buf = [0u8; 64];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf[..], &plain[mid..mid + 64]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tampering_only_breaks_its_own_block() {
        let dir = temp_dir("tamper");
        let plain = sample(DEFAULT_BLOCK as usize * 2);
        let (path, header) = roundtrip(&dir, &plain);

        // 改第 1 块密文里的一个字节
        let mut raw = fs::read(&path).unwrap();
        let target = header.body_offset(1) as usize + 10;
        raw[target] ^= 0xFF;
        fs::write(&path, &raw).unwrap();

        // 第 0 块照常可读
        let mut reader = BlockReader::open(&path, &key()).unwrap();
        let mut head = vec![0u8; 128];
        reader.read_exact(&mut head).unwrap();
        assert_eq!(&head[..], &plain[..128]);

        // 读到第 1 块才报错，而不是整文件报废
        reader.seek(SeekFrom::Start(DEFAULT_BLOCK as u64)).unwrap();
        let err = reader.read(&mut head).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_file_has_no_blocks() {
        let dir = temp_dir("empty");
        let (path, header) = roundtrip(&dir, &[]);
        assert_eq!(header.block_count(), 0);
        assert_eq!(header.file_len(), HEADER_LEN as u64);
        assert_eq!(fs::metadata(&path).unwrap().len(), HEADER_LEN as u64);

        let mut reader = BlockReader::open(&path, &key()).unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_file_is_rejected_by_header_check() {
        let dir = temp_dir("trunc");
        let plain = sample(DEFAULT_BLOCK as usize + 500);
        let (path, _) = roundtrip(&dir, &plain);

        let mut raw = fs::read(&path).unwrap();
        raw.truncate(raw.len() - 8);
        fs::write(&path, &raw).unwrap();

        assert!(header_of(&path).is_none(), "少一块的头必须被拒");
        assert!(matches!(
            BlockReader::open(&path, &key()),
            Err(CryptoError::BadContainer)
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_key_cannot_decrypt() {
        let dir = temp_dir("wrongkey");
        let plain = sample(2048);
        let (path, _) = roundtrip(&dir, &plain);

        // 头部是明文，所以能打开；解第一块时被 tag 拦下
        let mut reader = BlockReader::open(&path, &[9u8; KEY_LEN]).unwrap();
        let mut buf = vec![0u8; 1024];
        assert!(reader.read_exact(&mut buf).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn random_access_matches_full_read() {
        let dir = temp_dir("random");
        let plain = sample(DEFAULT_BLOCK as usize * 2 + 777);
        let (path, _) = roundtrip(&dir, &plain);

        let mut reader = BlockReader::open(&path, &key()).unwrap();
        let mut seed = 12345u64;
        for _ in 0..200 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let pos = (seed >> 33) as usize % plain.len();
            let want = ((seed >> 8) as usize % 4096).min(plain.len() - pos);
            reader.seek(SeekFrom::Start(pos as u64)).unwrap();
            let mut buf = vec![0u8; want.max(1)];
            reader.read_exact(&mut buf[..want]).unwrap();
            assert_eq!(&buf[..want], &plain[pos..pos + want], "偏移 {pos} 读错");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seal_bytes_uses_the_same_layout_as_encrypt_file() {
        let dir = temp_dir("bytes");
        let plain = sample(5000);

        // 内存版写出来的字节，流式读取器必须能照着解开（同一种布局）
        let sealed = seal_bytes(&key(), &plain).unwrap();
        let path = dir.join("from_bytes.img");
        fs::write(&path, &sealed).unwrap();

        let header = header_of(&path).expect("内存版必须也是合法的 TG02");
        assert_eq!(header.plain_len, plain.len() as u64);
        assert_eq!(header.block_size, DEFAULT_BLOCK);

        let mut reader = BlockReader::open(&path, &key()).unwrap();
        let mut back = Vec::new();
        reader.read_to_end(&mut back).unwrap();
        assert_eq!(back, plain);

        // 反过来：流式加密的结果，open_all 也要能整份解出来
        let src = dir.join("src.bin");
        let dst = dir.join("dst.img");
        fs::write(&src, &plain).unwrap();
        encrypt_file(&key(), &src, &dst).unwrap();
        assert_eq!(open_all(&key(), &dst).unwrap(), plain);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn absurd_header_fields_are_rejected() {
        let mut buf = Header {
            block_size: DEFAULT_BLOCK,
            plain_len: 100,
            nonce_prefix: [0u8; 8],
        }
        .to_bytes();
        // 块大小 0 会让块号算式除零
        buf[4..8].copy_from_slice(&0u32.to_be_bytes());
        assert!(parse_header(&buf, HEADER_LEN as u64 + 116).is_none());
        // 块大小超出上限
        buf[4..8].copy_from_slice(&(64u32 << 20).to_be_bytes());
        assert!(parse_header(&buf, 0).is_none());
        // 魔数不对
        buf[..4].copy_from_slice(b"TG01");
        assert!(parse_header(&buf, 0).is_none());
    }

    #[test]
    fn seek_past_end_reads_zero() {
        let dir = temp_dir("pastend");
        let plain = sample(100);
        let (path, _) = roundtrip(&dir, &plain);

        let mut reader = BlockReader::open(&path, &key()).unwrap();
        assert_eq!(reader.seek(SeekFrom::Start(1000)).unwrap(), 1000);
        let mut buf = [0u8; 4];
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        assert!(reader.seek(SeekFrom::Current(-2000)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
