//! 视频：Media Foundation 解码到 RGBA 帧，再由界面逐帧上传成纹理。
//!
//! 三条设计约束决定了这里的形状：
//!
//! 1. **不许出现独立窗口**。画面进 egui 的纹理，所以主窗口那份「排除捕获」
//!    （`WDA_EXCLUDEFROMCAPTURE`）天然覆盖视频，播放时不会漏出一块能截到的区域；
//! 2. **不许落盘**。`IMFByteStream` 自己实现，底下就是 `tg_core::BlockReader`
//!    （按块解密）；MF 以为在读一个普通文件，实际上一次明文都没写到磁盘；
//! 3. **声音交给 rodio**。symphonia 已经能吃 MP4/M4A 里的音轨，视频文件只是多
//!    了一条视频轨，复用同一套音频引擎就不必再走一遍 MF 的音频类型协商。
//!    音轨解不出来的文件（AVI/WMV 之类）静音播视频，界面会说清楚。

use std::path::Path;
use tg_core::{Error, Probe, Result};

/// MF 只认「能读能 seek」，不关心底下是明文文件还是密文块读取器。
pub trait ReadSeek: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> ReadSeek for T {}

pub fn probe(path: &Path) -> Result<Probe> {
    imp::probe(path)
}

#[cfg(not(windows))]
mod imp {
    //! 非 Windows 平台：接口形状保持一致，界面那一份代码才能通用。
    use super::*;
    use tg_core::BlockReader;

    pub struct Frame {
        pub pts_ms: u64,
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
    }

    pub enum Event {
        Frame(Frame),
        Eos,
        Error(String),
    }

    pub struct VideoPlayer {
        pub rx: std::sync::mpsc::Receiver<Event>,
        pub duration_ms: u64,
        pub width: u32,
        pub height: u32,
        pub eos: bool,
        pub silent_reason: Option<String>,
    }

    impl VideoPlayer {
        pub fn open(
            _video: Box<dyn ReadSeek>,
            _video_len: u64,
            _audio: Option<BlockReader>,
            _duration_hint: u64,
            _audio_duration_hint: u64,
            _name: &str,
        ) -> std::result::Result<Self, String> {
            Err("这台机器不是 Windows，视频播放暂未实现".into())
        }

        pub fn position_ms(&self) -> u64 {
            0
        }

        pub fn is_playing(&self) -> bool {
            false
        }

        pub fn toggle(&mut self) {}

        pub fn seek_to(&mut self, _ms: u64) {}
    }

    pub fn probe(_path: &Path) -> Result<Probe> {
        Err(Error::UnsupportedFormat(
            "这台机器不是 Windows，视频播放暂未实现".into(),
        ))
    }
}

pub use imp::{Event as VideoEvent, Frame as VideoFrame, VideoPlayer};

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    use tg_core::BlockReader;
    use windows::core::{implement, GUID, HSTRING, IUnknown, Result as WinResult};
    use windows::Win32::Media::MediaFoundation::{
        IMFAsyncCallback, IMFAsyncResult, IMFAttributes, IMFAttributes_Impl, IMFByteStream,
        IMFByteStream_Impl, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
        MFCreateAsyncResult, MFCreateAttributes, MFCreateMediaType,
        MFCreateSourceReaderFromByteStream, MFBYTESTREAM_SEEK_ORIGIN, MFMediaType_Video,
        MFStartup, MFVideoFormat_RGB32, MF_ATTRIBUTES_MATCH_TYPE, MF_ATTRIBUTE_TYPE,
        MF_BYTESTREAM_CONTENT_TYPE, MF_BYTESTREAM_ORIGIN_NAME, MF_MT_FRAME_SIZE,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION, MFSTARTUP_NOSOCKET,
        MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ALL_STREAMS,
        MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Variant::VT_I8;

    /// 解码尺寸上限。逐帧要把 BGRA 转成 RGBA 再上传纹理，1080p30 光是这一趟
    /// 拷贝就 250 MB/s；缩到 960 宽足够看清，CPU 占用也回到正常水平。
    const MAX_W: u32 = 960;
    const MAX_H: u32 = 540;
    const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    /// MF 只需要在本进程启动一次（线程各自 CoInitialize）。
    fn startup() -> std::result::Result<(), String> {
        static ONCE: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        ONCE.get_or_init(|| {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                .map_err(|e| format!("Media Foundation 启动失败：{e}"))
        })
        .clone()
    }

    /// 每个解码线程都要自己 CoInitialize(MTA)。
    struct ComScope;

    impl ComScope {
        fn new() -> Self {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            Self
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    /// 把分块解密读取器伪装成一个可 seek 的字节流。
    ///
    /// 这是移动端 `MediaDataSource` 的对应物：MF 要第 N 字节，我们就解第
    /// `N / blockSize` 块。没有这一层，视频只能「整份解密进内存」或者「先写
    /// 一份明文到磁盘」，两条路都违背这个产品的前提。
    ///
    /// 除了 `IMFByteStream` 还得实现 `IMFAttributes`：MP4 的字节流处理器靠
    /// `MF_BYTESTREAM_CONTENT_TYPE` 认容器，真实的文件流自带一套属性，我们这条
    /// 自定义流没有的话，解析器直接回 `MF_E_UNSUPPORTED_BYTESTREAM_TYPE`。
    /// 这里不自己造轮子，内部持一个真的属性存储，把调用原样转过去。
    #[implement(IMFByteStream, IMFAttributes)]
    struct SealedStream {
        reader: Mutex<Box<dyn ReadSeek>>,
        len: u64,
        attrs: IMFAttributes,
        /// 最近一次 BeginRead 读到的字节数，EndRead 从这儿取
        last_read: Mutex<u32>,
    }

    impl SealedStream {
        fn new(mut input: Box<dyn ReadSeek>, len: u64, name: &str) -> WinResult<Self> {
            // 长度必须是「解密后能读到的字节数」。调用方若误传密文文件大小，
            // MP4 解析器会去假文件尾找 moov，直接把整条流判成空的。
            let measured = input
                .seek(std::io::SeekFrom::End(0))
                .map_err(io_err)?;
            let _ = input.seek(std::io::SeekFrom::Start(0)).map_err(io_err)?;
            let len = if measured > 0 { measured } else { len };

            let mut raw: Option<IMFAttributes> = None;
            let attrs = unsafe {
                MFCreateAttributes(&mut raw, 4)?;
                raw.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?
            };
            let origin = HSTRING::from(url_hint(name));
            unsafe {
                // 认容器靠这两个：内容类型决定派哪个处理器，原名用来显示与兜底判断
                let _ = attrs.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &content_type(name));
                let _ = attrs.SetString(&MF_BYTESTREAM_ORIGIN_NAME, &origin);
            }
            Ok(Self {
                reader: Mutex::new(input),
                len,
                attrs,
                last_read: Mutex::new(0),
            })
        }
    }

    impl IMFAttributes_Impl for SealedStream_Impl {
        fn GetItem(&self, guidkey: *const GUID, pvalue: *mut PROPVARIANT) -> WinResult<()> {
            unsafe { self.attrs.GetItem(guidkey, Some(pvalue)) }
        }

        fn GetItemType(&self, guidkey: *const GUID) -> WinResult<MF_ATTRIBUTE_TYPE> {
            unsafe { self.attrs.GetItemType(guidkey) }
        }

        fn GetUINT32(&self, guidkey: *const GUID) -> WinResult<u32> {
            unsafe { self.attrs.GetUINT32(guidkey) }
        }

        fn GetUINT64(&self, guidkey: *const GUID) -> WinResult<u64> {
            unsafe { self.attrs.GetUINT64(guidkey) }
        }

        fn GetStringLength(&self, guidkey: *const GUID) -> WinResult<u32> {
            unsafe { self.attrs.GetStringLength(guidkey) }
        }

        fn GetString(
            &self,
            guidkey: *const GUID,
            pwszvalue: windows::core::PWSTR,
            cchbufsize: u32,
            pcchlength: *mut u32,
        ) -> WinResult<()> {
            let buf = unsafe { std::slice::from_raw_parts_mut(pwszvalue.0, cchbufsize as usize) };
            unsafe { self.attrs.GetString(guidkey, buf, Some(pcchlength)) }
        }

        fn GetAllocatedString(
            &self,
            guidkey: *const GUID,
            ppwszvalue: *mut windows::core::PWSTR,
            pcchlength: *mut u32,
        ) -> WinResult<()> {
            unsafe { self.attrs.GetAllocatedString(guidkey, ppwszvalue, pcchlength) }
        }

        fn GetBlobSize(&self, guidkey: *const GUID) -> WinResult<u32> {
            unsafe { self.attrs.GetBlobSize(guidkey) }
        }

        fn GetBlob(
            &self,
            guidkey: *const GUID,
            pbuf: *mut u8,
            cbbufsize: u32,
            pcbblobsize: *mut u32,
        ) -> WinResult<()> {
            let buf = unsafe { std::slice::from_raw_parts_mut(pbuf, cbbufsize as usize) };
            unsafe { self.attrs.GetBlob(guidkey, buf, Some(pcbblobsize)) }
        }

        fn GetCount(&self) -> WinResult<u32> {
            unsafe { self.attrs.GetCount() }
        }

        fn LockStore(&self) -> WinResult<()> {
            unsafe { self.attrs.LockStore() }
        }

        fn UnlockStore(&self) -> WinResult<()> {
            unsafe { self.attrs.UnlockStore() }
        }

        // 解码器只读不写；写操作如实回「不支持」，比假装成功安全。
        fn SetItem(&self, _k: *const GUID, _v: *const PROPVARIANT) -> WinResult<()> {
            Err(not_impl())
        }

        fn DeleteItem(&self, _k: *const GUID) -> WinResult<()> {
            Err(not_impl())
        }

        fn DeleteAllItems(&self) -> WinResult<()> {
            Err(not_impl())
        }

        fn SetUINT32(&self, _k: *const GUID, _v: u32) -> WinResult<()> {
            Err(not_impl())
        }

        fn SetUINT64(&self, _k: *const GUID, _v: u64) -> WinResult<()> {
            Err(not_impl())
        }

        fn SetDouble(&self, _k: *const GUID, _v: f64) -> WinResult<()> {
            Err(not_impl())
        }

        fn SetGUID(&self, _k: *const GUID, _v: *const GUID) -> WinResult<()> {
            Err(not_impl())
        }

        fn SetString(&self, _k: *const GUID, _v: &windows::core::PCWSTR) -> WinResult<()> {
            Err(not_impl())
        }

        fn SetBlob(&self, _k: *const GUID, _buf: *const u8, _len: u32) -> WinResult<()> {
            Err(not_impl())
        }

        fn SetUnknown(
            &self,
            _k: *const GUID,
            _v: windows::core::Ref<IUnknown>,
        ) -> WinResult<()> {
            Err(not_impl())
        }

        fn GetUnknown(
            &self,
            _k: *const GUID,
            _riid: *const GUID,
            _ppv: *mut *mut core::ffi::c_void,
        ) -> WinResult<()> {
            Err(not_impl())
        }

        fn GetAllocatedBlob(
            &self,
            _k: *const GUID,
            _ppbuf: *mut *mut u8,
            _pcbsize: *mut u32,
        ) -> WinResult<()> {
            Err(not_impl())
        }

        fn GetDouble(&self, guidkey: *const GUID) -> WinResult<f64> {
            unsafe { self.attrs.GetDouble(guidkey) }
        }

        fn GetGUID(&self, guidkey: *const GUID) -> WinResult<GUID> {
            unsafe { self.attrs.GetGUID(guidkey) }
        }

        fn CompareItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> WinResult<windows::core::BOOL> {
            unsafe { self.attrs.CompareItem(guidkey, value) }
        }

        fn Compare(
            &self,
            _ptheirs: windows::core::Ref<IMFAttributes>,
            _matchtype: MF_ATTRIBUTES_MATCH_TYPE,
        ) -> WinResult<windows::core::BOOL> {
            Err(not_impl())
        }

        fn GetItemByIndex(
            &self,
            unindex: u32,
            pguidkey: *mut GUID,
            pvalue: *mut PROPVARIANT,
        ) -> WinResult<()> {
            unsafe { self.attrs.GetItemByIndex(unindex, pguidkey, Some(pvalue)) }
        }

        fn CopyAllItems(&self, _pdest: windows::core::Ref<IMFAttributes>) -> WinResult<()> {
            Err(not_impl())
        }
    }

    impl IMFByteStream_Impl for SealedStream_Impl {
        fn GetCapabilities(&self) -> WinResult<u32> {
            // MFBYTESTREAM_IS_READABLE | MFBYTESTREAM_IS_SEEKABLE
            Ok(0x0000_0001 | 0x0000_0004)
        }

        fn GetLength(&self) -> WinResult<u64> {
            Ok(self.len)
        }

        fn SetLength(&self, _len: u64) -> WinResult<()> {
            Err(not_impl())
        }

        fn GetCurrentPosition(&self) -> WinResult<u64> {
            let mut r = self.reader.lock().map_err(|_| poisoned())?;
            r.stream_position().map_err(io_err)
        }

        fn SetCurrentPosition(&self, pos: u64) -> WinResult<()> {
            let mut r = self.reader.lock().map_err(|_| poisoned())?;
            r.seek(std::io::SeekFrom::Start(pos)).map_err(io_err)?;
            Ok(())
        }

        fn IsEndOfStream(&self) -> WinResult<windows::core::BOOL> {
            let mut r = self.reader.lock().map_err(|_| poisoned())?;
            let pos = r.stream_position().map_err(io_err)?;
            Ok(windows::core::BOOL::from(pos >= self.len))
        }

        fn Read(&self, pb: *mut u8, cb: u32, pcbread: *mut u32) -> WinResult<()> {
            let mut r = self.reader.lock().map_err(|_| poisoned())?;
            let want = cb as usize;
            let mut filled = 0usize;
            // 分块解密单次只给到块尾，循环读到够数或真到 EOF
            while filled < want {
                let dst = unsafe { std::slice::from_raw_parts_mut(pb.add(filled), want - filled) };
                match std::io::Read::read(&mut **r, dst) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) => return Err(io_err(e)),
                }
            }
            unsafe { pcbread.write(filled as u32) };
            Ok(())
        }

        /// MP4 的字节流处理器是纯异步的：它只发 `BeginRead`，从不调同步 `Read`。
        /// 这里同步把数据读好再回调，对调用方来说仍然是「异步完成」。
        fn BeginRead(
            &self,
            pb: *mut u8,
            cb: u32,
            pcallback: windows::core::Ref<IMFAsyncCallback>,
            punkstate: windows::core::Ref<windows::core::IUnknown>,
        ) -> WinResult<()> {
            let mut read = 0u32;
            self.Read(pb, cb, &mut read)?;
            *self.last_read.lock().map_err(|_| poisoned())? = read;

            let callback = pcallback.as_ref().ok_or_else(not_impl)?;
            let result = unsafe { MFCreateAsyncResult(None, callback, punkstate.as_ref()) }?;
            unsafe { callback.Invoke(&result) }
        }

        fn EndRead(&self, _presult: windows::core::Ref<IMFAsyncResult>) -> WinResult<u32> {
            let read = *self.last_read.lock().map_err(|_| poisoned())?;
            Ok(read)
        }

        fn Write(&self, _pb: *const u8, _cb: u32) -> WinResult<u32> {
            Err(not_impl())
        }

        fn BeginWrite(
            &self,
            _pb: *const u8,
            _cb: u32,
            _pcallback: windows::core::Ref<IMFAsyncCallback>,
            _punkstate: windows::core::Ref<windows::core::IUnknown>,
        ) -> WinResult<()> {
            Err(not_impl())
        }

        fn EndWrite(&self, _presult: windows::core::Ref<IMFAsyncResult>) -> WinResult<u32> {
            Err(not_impl())
        }

        fn Seek(
            &self,
            origin: MFBYTESTREAM_SEEK_ORIGIN,
            offset: i64,
            _flags: u32,
        ) -> WinResult<u64> {
            let mut r = self.reader.lock().map_err(|_| poisoned())?;
            // MFBYTESTREAM_SEEK_ORIGIN: 0=Start, 1=Current
            let from = if origin.0 == 1 {
                std::io::SeekFrom::Current(offset)
            } else {
                std::io::SeekFrom::Start(offset.max(0) as u64)
            };
            r.seek(from).map_err(io_err)
        }

        fn Flush(&self) -> WinResult<()> {
            Ok(())
        }

        fn Close(&self) -> WinResult<()> {
            Ok(())
        }
    }

    fn poisoned() -> windows::core::Error {
        windows::core::Error::from(windows::core::HRESULT(0x8000_FFFFu32 as i32))
    }

    fn not_impl() -> windows::core::Error {
        windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL)
    }

    /// io 错误映射成 HRESULT，别让 MF 只报「未知错误」。
    fn io_err(e: std::io::Error) -> windows::core::Error {
        windows::core::Error::from(windows::core::HRESULT(
            0x8007_0000u32 as i32 | (e.raw_os_error().unwrap_or(1) & 0xFFFF),
        ))
    }

    /// 一个已经打开的视频源：读取器 + 时长 + 原始画面尺寸。
    struct Source {
        reader: IMFSourceReader,
        /// 读取器内部持有它的引用，但这里仍然留一份，免得解析器提前被回收。
        _source: Option<IMFMediaSource>,
        duration_ms: u64,
        native: (u32, u32),
    }

    /// 交给 MF 的「假 URL」：只用来提示容器类型，绝不会被真的打开。
    ///
    /// `MFCreateSourceReaderFromByteStream` 走的是「无 URL」解析，而 MP4 的字节流
    /// 处理器只认 `MF_BYTESTREAM_CONTENT_TYPE` 或 URL 后缀（我们这条自定义流没有
    /// 属性存储，于是它直接报 `MF_E_UNSUPPORTED_BYTESTREAM_TYPE`）。改成显式调
    /// `IMFSourceResolver::CreateObjectFromByteStream` 并给一个带后缀的提示名，
    /// 解析器就知道该派哪个处理器了。
    fn url_hint(name: &str) -> String {
        format!("sealed.{}", ext_of(name).unwrap_or_else(|| "mp4".into()))
    }

    fn ext_of(name: &str) -> Option<String> {
        Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
    }

    /// 扩展名 → MIME。MF 按内容类型挑字节流处理器，认不出就整条链断在这里。
    fn content_type(name: &str) -> HSTRING {
        let mime = match ext_of(name).as_deref() {
            Some("mov") => "video/quicktime",
            Some("m4a") => "audio/mp4",
            Some("avi") => "video/avi",
            Some("wmv") | Some("asf") => "video/x-ms-wmv",
            Some("mkv") => "video/x-matroska",
            Some("webm") => "video/webm",
            // mp4 / m4v / 以及没后缀的，都按 MP4 试：Windows 上这条最常见
            _ => "video/mp4",
        };
        HSTRING::from(mime)
    }

    fn open_source(
        input: Box<dyn ReadSeek>,
        len: u64,
        name: &str,
    ) -> std::result::Result<Source, String> {
        startup()?;
        let stream: IMFByteStream = SealedStream::new(input, len, name)
            .map_err(werr)?
            .into();

        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2).map_err(werr)?;
            let attrs = attrs.ok_or("创建属性失败")?;
            // 没这一项 MF 不会替我们缩放画面，只能原尺寸往外吐
            let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);

            let reader = MFCreateSourceReaderFromByteStream(&stream, &attrs)
                .map_err(|e| format!("这个文件打不开：{}", werr(e)))?;

            // 只留视频轨：声音由 symphonia 走另一条路
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader
                .SetStreamSelection(VIDEO_STREAM, true)
                .map_err(|_| "没有找到视频轨道（纯音频文件请按音频导入）".to_string())?;

            let duration_ms = presentation_duration_ms(&reader).unwrap_or(0);
            let native = reader
                .GetNativeMediaType(VIDEO_STREAM, 0)
                .ok()
                .and_then(|mt| frame_size(&mt))
                .unwrap_or((0, 0));

            Ok(Source {
                reader,
                _source: None,
                duration_ms,
                native,
            })
        }
    }

    fn werr(e: windows::core::Error) -> String {
        format!("Media Foundation：{e}")
    }

    /// `MF_PD_DURATION` 是 VT_UI8，单位 100ns。其它类型说明这个文件没给时长。
    fn presentation_duration_ms(reader: &IMFSourceReader) -> Option<u64> {
        use windows::Win32::System::Variant::VT_UI8;
        unsafe {
            let pv: PROPVARIANT = reader
                .GetPresentationAttribute(
                    MF_SOURCE_READER_MEDIASOURCE.0 as u32,
                    &MF_PD_DURATION,
                )
                .ok()?;
            // `PROPVARIANT` 里嵌着 ManuallyDrop 联合体，读写都要显式解一层引用
            let inner = &*pv.Anonymous.Anonymous;
            if inner.vt != VT_UI8 {
                return None;
            }
            let ms = inner.Anonymous.uhVal / 10_000;
            (ms > 0).then_some(ms)
        }
    }

    fn frame_size(media_type: &IMFMediaType) -> Option<(u32, u32)> {
        unsafe {
            let packed = media_type.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            Some(((packed >> 32) as u32, packed as u32))
        }
    }

    /// 请求 RGB32 输出，并顺便让 MF 把画面缩放到 `w × h`。
    fn request_rgb32(reader: &IMFSourceReader, w: u32, h: u32) -> WinResult<()> {
        unsafe {
            let mt = MFCreateMediaType()?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            mt.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
            reader.SetCurrentMediaType(VIDEO_STREAM, None, &mt)
        }
    }

    /// 把原生尺寸按上限等比缩一下，宽高都取偶数（部分解码器硬要求）。
    fn fit(w: u32, h: u32) -> (u32, u32) {
        if w == 0 || h == 0 {
            return (MAX_W, MAX_H);
        }
        if w <= MAX_W && h <= MAX_H {
            return ((w & !1).max(2), (h & !1).max(2));
        }
        let scale = (MAX_W as f32 / w as f32).min(MAX_H as f32 / h as f32);
        let nw = ((w as f32 * scale) as u32 & !1).max(2);
        let nh = ((h as f32 * scale) as u32 & !1).max(2);
        (nw, nh)
    }

    /// 导入体检：能不能开、多长、多大、首帧长什么样。
    pub fn probe(path: &Path) -> Result<Probe> {
        // 探测发生在导入之前，读到的是磁盘上的明文原件
        let file =
            std::fs::File::open(path).map_err(|e| Error::UnsupportedFormat(e.to_string()))?;
        let len = file
            .metadata()
            .map_err(|e| Error::UnsupportedFormat(e.to_string()))?
            .len();
        let src = open_source(Box::new(file), len, &path.to_string_lossy())
            .map_err(|e| Error::UnsupportedFormat(format!("无法解码这个视频：{e}")))?;

        let (w, h) = fit(src.native.0, src.native.1);
        let thumb = first_frame(&src.reader, w, h);

        Ok(Probe {
            kind: tg_core::MediaKind::Video,
            width: src.native.0,
            height: src.native.1,
            duration_ms: src.duration_ms,
            thumb_jpeg: thumb,
        })
    }

    /// 解一帧做封面。失败就当没有封面，不影响导入。
    fn first_frame(reader: &IMFSourceReader, w: u32, h: u32) -> Option<Vec<u8>> {
        request_rgb32(reader, w, h).ok()?;
        let (bgra, fw, fh) = read_one(reader, w, h)?;
        let rgba = bgra_to_rgba(&bgra, fw, fh);
        let img = image::RgbaImage::from_raw(fw, fh, rgba)?;
        let mut jpeg = Vec::new();
        let mut cursor = std::io::Cursor::new(&mut jpeg);
        image::DynamicImage::ImageRgba8(img)
            .thumbnail(400, 400)
            .to_rgb8()
            .write_to(&mut cursor, image::ImageFormat::Jpeg)
            .ok()?;
        Some(jpeg)
    }

    /// 读一包，转成 BGRA 字节。
    fn read_one(
        reader: &IMFSourceReader,
        w: u32,
        h: u32,
    ) -> Option<(Vec<u8>, u32, u32)> {
        unsafe {
            let mut actual = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            reader
                .ReadSample(
                    VIDEO_STREAM,
                    0,
                    Some(&mut actual),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .ok()?;
            sample_bytes(&sample?, w, h)
        }
    }

    fn sample_bytes(sample: &IMFSample, w: u32, h: u32) -> Option<(Vec<u8>, u32, u32)> {
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut current = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut current)).ok()?;
            let mut data = vec![0u8; current as usize];
            if !ptr.is_null() && current > 0 {
                std::ptr::copy_nonoverlapping(ptr, data.as_mut_ptr(), current as usize);
            }
            let _ = buffer.Unlock();

            // RGB32 不带尺寸，按「请求的 w×h 每像素 4 字节」对一下；
            // 对不上就按行数反推，避免宽高算错导致画面斜着裂开
            let expect = (w as usize * h as usize * 4).max(4);
            if data.len() != expect && data.len() % 4 == 0 && w > 0 {
                let rows = data.len() / 4 / w as usize;
                if rows > 0 && (data.len() / 4) % rows == 0 {
                    return Some((data, w, rows as u32));
                }
            }
            Some((data, w, h))
        }
    }

    /// BGRX → RGBA。
    fn bgra_to_rgba(b: &[u8], w: u32, h: u32) -> Vec<u8> {
        let n = (w as usize * h as usize).min(b.len() / 4);
        let mut out = vec![0u8; n * 4];
        for i in 0..n {
            let o = i * 4;
            out[o] = b[o + 2];
            out[o + 1] = b[o + 1];
            out[o + 2] = b[o];
            out[o + 3] = 255;
        }
        out
    }

    /// 解码出来的一帧。
    pub struct Frame {
        pub pts_ms: u64,
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
    }

    pub enum Event {
        Frame(Frame),
        /// 播到末尾
        Eos,
        Error(String),
    }

    enum Cmd {
        Seek(u64),
        Stop,
    }

    /// 一个正在播的视频。
    pub struct VideoPlayer {
        pub rx: Receiver<Event>,
        cmd: Sender<Cmd>,
        pub duration_ms: u64,
        pub width: u32,
        pub height: u32,
        /// 声音。音轨解不出来时为 `None`，画面照播。
        pub audio: Option<crate::media::audio::AudioPlayer>,
        /// 无音轨时用它当时钟
        started: Instant,
        paused_at: Option<Instant>,
        paused_for: std::time::Duration,
        pub eos: bool,
        /// 音轨解不出来时的说明（界面要如实告诉用户）
        pub silent_reason: Option<String>,
    }

    impl VideoPlayer {
        pub fn open(
            video: Box<dyn ReadSeek>,
            video_len: u64,
            audio: Option<BlockReader>,
            duration_hint: u64,
            audio_duration_hint: u64,
            name: &str,
        ) -> std::result::Result<Self, String> {
            let name = name.to_owned();
            let (tx, rx) = std::sync::mpsc::sync_channel::<Event>(4);
            let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Cmd>();
            // `IMFSourceReader` 是 COM 指针，不是 Send：源必须在解码线程里打开，
            // 尺寸与时长通过这个通道回传一次。
            let (meta_tx, meta_rx) =
                std::sync::mpsc::channel::<std::result::Result<(u64, (u32, u32), (u32, u32)), String>>();

            std::thread::Builder::new()
                .name("tuguan-video".into())
                .spawn(move || {
                    let _com = ComScope::new();
                    let src = match open_source(video, video_len, &name) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = meta_tx.send(Err(e));
                            return;
                        }
                    };
                    let (w, h) = fit(src.native.0, src.native.1);
                    let _ = meta_tx.send(Ok((src.duration_ms, src.native, (w, h))));
                    if let Err(e) = request_rgb32(&src.reader, w, h) {
                        let _ = tx.send(Event::Error(format!("画面格式不受支持：{e}")));
                        return;
                    }
                    loop {
                        // 先看有没有新指令：seek 要尽快生效，别解完一整包才理
                        match cmd_rx.try_recv() {
                            Ok(Cmd::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                return
                            }
                            Ok(Cmd::Seek(ms)) => {
                                if seek_media(&src.reader, ms).is_err() {
                                    let _ = tx.send(Event::Error("跳转失败".into()));
                                }
                                continue;
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        }

                        unsafe {
                            let mut actual = 0u32;
                            let mut flags = 0u32;
                            let mut ts = 0i64;
                            let mut sample: Option<IMFSample> = None;
                            if src
                                .reader
                                .ReadSample(
                                    VIDEO_STREAM,
                                    0,
                                    Some(&mut actual),
                                    Some(&mut flags),
                                    Some(&mut ts),
                                    Some(&mut sample),
                                )
                                .is_err()
                            {
                                let _ = tx.send(Event::Error("解码中断，文件可能已损坏".into()));
                                return;
                            }
                            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                                let _ = tx.send(Event::Eos);
                                return;
                            }
                            let Some(sample) = sample else { continue };
                            if ts < 0 {
                                continue;
                            }
                            let Some((bgra, fw, fh)) = sample_bytes(&sample, w, h) else {
                                continue;
                            };
                            let frame = Frame {
                                pts_ms: (ts as u64) / 10_000,
                                width: fw,
                                height: fh,
                                rgba: bgra_to_rgba(&bgra, fw, fh),
                            };
                            // 队列满就等着界面消费：解码领先太多没有意义
                            if tx.send(Event::Frame(frame)).is_err() {
                                return;
                            }
                        }
                    }
                })
                .map_err(|e| format!("起解码线程失败：{e}"))?;

            let meta = meta_rx
                .recv()
                .map_err(|_| "视频源启动失败".to_string())??;
            let (src_duration, native, (w, h)) = meta;
            let duration_ms = if src_duration > 0 {
                src_duration
            } else {
                duration_hint
            };
            let _ = native;

            let (audio, silent_reason) = match audio {
                Some(r) => match crate::media::audio::AudioPlayer::open(r, audio_duration_hint) {
                    Ok(a) => {
                        a.play();
                        (Some(a), None)
                    }
                    Err(e) => (
                        None,
                        Some(format!("这个视频的音轨没法解码，先静音播放（{e}）")),
                    ),
                },
                None => (None, Some("这个视频没有可用音轨，静音播放".into())),
            };

            Ok(Self {
                rx,
                cmd: cmd_tx,
                duration_ms,
                width: w,
                height: h,
                audio,
                started: Instant::now(),
                paused_at: None,
                paused_for: std::time::Duration::ZERO,
                eos: false,
                silent_reason,
            })
        }

        /// 当前播放位置。有音轨时以音频时钟为准，否则用墙钟并扣掉暂停时间。
        pub fn position_ms(&self) -> u64 {
            if self.eos {
                return self.duration_ms;
            }
            if let Some(a) = &self.audio {
                return a.position_ms().min(self.duration_ms).max(1);
            }
            self.wall_ms()
        }

        fn wall_ms(&self) -> u64 {
            let mut elapsed = self.started.elapsed();
            if let Some(p) = self.paused_at {
                elapsed = elapsed.saturating_sub(p.elapsed());
            }
            let elapsed = elapsed.saturating_sub(self.paused_for);
            (elapsed.as_millis() as u64).min(self.duration_ms)
        }

        pub fn is_playing(&self) -> bool {
            match &self.audio {
                Some(a) => a.is_playing(),
                None => self.paused_at.is_none() && !self.eos,
            }
        }

        pub fn toggle(&mut self) {
            if let Some(a) = &self.audio {
                a.toggle();
            }
            if let Some(p) = self.paused_at.take() {
                self.paused_for += p.elapsed();
                self.started = Instant::now() - self.paused_for;
            } else {
                self.paused_at = Some(Instant::now());
            }
        }

        pub fn seek_to(&mut self, ms: u64) {
            self.eos = false;
            if let Some(a) = &self.audio {
                a.seek_to(ms);
            }
            let _ = self.cmd.send(Cmd::Seek(ms));
            self.paused_for = std::time::Duration::from_millis(ms);
            self.started = Instant::now() - self.paused_for;
        }
    }

    impl Drop for VideoPlayer {
        fn drop(&mut self) {
            let _ = self.cmd.send(Cmd::Stop);
        }
    }

    /// 按媒体时间轴跳转（`GUID_NULL` + `VT_I8`，单位 100ns），SourceReader 的标准用法。
    fn seek_media(reader: &IMFSourceReader, ms: u64) -> WinResult<()> {
        unsafe {
            let mut pv: PROPVARIANT = std::mem::zeroed();
            (*pv.Anonymous.Anonymous).vt = VT_I8;
            (*pv.Anonymous.Anonymous).Anonymous.hVal = ms as i64 * 10_000;
            let guid: GUID = GUID::from_u128(0);
            reader.SetCurrentPosition(&guid, &pv)
        }
    }

    #[cfg(test)]
    mod tests {
        //! 拿真文件跑一遍：`testdata/sample.mp4` 是 3 秒 320×240 30fps 的 H.264
        //! 加一条 AAC 44.1k 立体声，画面是个从左往右走的方块。MF 这条链（自定义
        //! 字节流 → SourceReader → RGB32 → RGBA）光靠编译通过说明不了什么，必须
        //! 真解出帧来。

        use super::*;
        use std::path::PathBuf;
        use std::time::{Duration, Instant};

        fn sample() -> PathBuf {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/sample.mp4")
        }

        /// 把样本封成 `TG02`，返回（密文路径，密钥）。
        fn sealed(tag: &str) -> (PathBuf, [u8; 32]) {
            let dir = std::env::temp_dir()
                .join(format!("tuguan-video-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("v.tg");
            let key = [0x3Cu8; 32];
            tg_core::container::encrypt_file(&key, &sample(), &out).unwrap();
            (out, key)
        }

        #[test]
        fn probe_reports_size_and_duration_of_a_real_mp4() {
            let p = probe(&sample()).expect("探测器读不了这个 mp4");
            assert_eq!(p.kind, tg_core::MediaKind::Video);
            assert_eq!((p.width, p.height), (320, 240));
            assert!(
                (2900..=3100).contains(&p.duration_ms),
                "时长不对：{} ms",
                p.duration_ms
            );
            let thumb = p.thumb_jpeg.expect("首帧应当能当封面");
            assert!(thumb.len() > 500, "封面太小，多半是空图：{} 字节", thumb.len());
        }

        #[test]
        fn sealed_mp4_decodes_through_the_custom_byte_stream() {
            let (path, key) = sealed("play");
            let video = BlockReader::open(&path, &key).unwrap();
            // 明文长度，不是磁盘上密文文件的大小
            let len = video.len();
            let audio = BlockReader::open(&path, &key).unwrap();

            let player = VideoPlayer::open(Box::new(video), len, Some(audio), 3000, 3000, "sample.mp4")
                .expect("播放器起不来");

            assert_eq!((player.width, player.height), (320, 240));
            assert!(
                (2900..=3100).contains(&player.duration_ms),
                "时长不对：{} ms",
                player.duration_ms
            );

            let deadline = Instant::now() + Duration::from_millis(1500);
            let mut frames = 0;
            let mut first: Option<Vec<u8>> = None;
            let mut changed = false;
            let mut last_pts = 0u64;
            while Instant::now() < deadline {
                match player.rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(Event::Frame(f)) => {
                        assert_eq!(
                            f.rgba.len(),
                            (f.width * f.height * 4) as usize,
                            "帧缓冲大小和尺寸对不上"
                        );
                        assert_eq!((f.width, f.height), (320, 240));
                        assert!(f.pts_ms >= last_pts, "帧时间倒退了");
                        last_pts = f.pts_ms;
                        match &first {
                            Some(prev) if prev != &f.rgba => changed = true,
                            Some(_) => {}
                            None => first = Some(f.rgba.clone()),
                        }
                        frames += 1;
                    }
                    Ok(Event::Eos) => break,
                    Ok(Event::Error(e)) => panic!("解码出错：{e}"),
                    Err(_) => {}
                }
            }

            assert!(frames >= 20, "1.5 秒只解出 {frames} 帧，说明解码没跑起来");
            assert!(changed, "画面一直没变，卡在第一帧");
            // CI 机器常没有声卡：有输出设备就必须出声；没有设备时允许静音降级，
            // 但降级原因必须是「设备」而不是「音轨解不出来」
            if rodio::OutputStream::try_default().is_ok() {
                assert_eq!(player.silent_reason, None, "音轨应当是能播的");
            } else {
                let why = player.silent_reason.as_deref().unwrap_or("");
                assert!(
                    why.contains("音频设备"),
                    "没有声卡时应当以设备原因静音，实际：{why:?}"
                );
            }
        }
    }
}
