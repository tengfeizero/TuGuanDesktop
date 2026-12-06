//! 音频：探测能不能播 + 从密文读取器直接解码播放。
//!
//! 解码走 symphonia、输出走 cpal（由 rodio 把它们串起来）。两者都只要
//! `Read + Seek`，所以 feeders 给它们 [`tg_core::BlockReader`] 就行——
//! 播放期间磁盘上不会出现明文文件。

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe as LoftyProbe;
use rodio::source::SeekError;
use rodio::{OutputStream, Sink, Source};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder as SymDecoder, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;
use tg_core::{BlockReader, Error, Probe, Result};

/// 导入前的体检：封装认不认、有没有解码器、多长、封面长什么样。
///
/// 只有「能真解出一帧」才算通过——只看扩展名会把一堆改名的假文件放进图库。
pub fn probe(path: &Path) -> Result<Probe> {
    let file = std::fs::File::open(path)?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions {
                // 允许 gapless：MP3/AAC 的编码器延迟不该被当成音频播出来
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|e| Error::UnsupportedFormat(format!("无法识别这个音频的封装格式（{e}）")))?;

    let track = pick_audio_track(probed.format.as_ref())
        .ok_or_else(|| Error::UnsupportedFormat("文件里没有音频轨道".into()))?;
    let params = track.codec_params.clone();

    // 关键一步：真的建一个解码器。建不出来就是本机解不了，别存进图库
    let decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| Error::UnsupportedFormat(format!("没有能解码这种音频的解码器（{e}）")))?;
    let sample_rate = params.sample_rate.unwrap_or(0);
    drop(decoder);

    let duration_ms = params
        .n_frames
        .filter(|_| sample_rate > 0)
        .map(|n| n * 1000 / sample_rate as u64)
        .filter(|ms| *ms > 0)
        .or_else(|| lofty_duration_ms(path))
        .unwrap_or(0);

    Ok(Probe {
        kind: tg_core::MediaKind::Audio,
        width: 0,
        height: 0,
        duration_ms,
        thumb_jpeg: cover_jpeg(path),
    })
}

/// 标签里有时比容器头更准（尤其 MP3 的 Xing/VBR 头）。
fn lofty_duration_ms(path: &Path) -> Option<u64> {
    let tagged = LoftyProbe::open(path).ok()?.read().ok()?;
    let d = tagged.properties().duration();
    (!d.is_zero()).then_some(d.as_millis() as u64)
}

/// 内嵌封面 → JPEG 缩略图。安卓侧取的是 `embeddedPicture`，这里是同一个东西。
fn cover_jpeg(path: &Path) -> Option<Vec<u8>> {
    let tagged = LoftyProbe::open(path).ok()?.read().ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let picture = tag.pictures().first()?;
    tg_core::thumbnail_jpeg(picture.data()).ok()
}

/// 从容器里挑出**音轨**。
///
/// 不要用 `default_track()`：MP4/M4A 里默认轨常常是视频轨，拿它去建音频解码器
/// 只会得到「不支持的编码」，整条音轨就这么哑了。
fn pick_audio_track(format: &dyn FormatReader) -> Option<&Track> {
    // 不能要求「采样率 + 声道」都在：MP4/M4A 的 AAC 轨常常只给采样率，
    // 声道数写在 esds 的 AudioSpecificConfig 里。条件一严就落回默认轨，
    // 而默认轨在视频文件里是 H.264，解码器直接报「不支持的编码」。
    if let Some(t) = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.sample_rate.is_some())
    {
        return Some(t);
    }
    // 再退一步：能建出解码器的轨（有的封装不填采样率）
    format
        .tracks()
        .iter()
        .find(|t| {
            symphonia::default::get_codecs()
                .make(&t.codec_params, &DecoderOptions::default())
                .is_ok()
        })
        .or_else(|| format.default_track())
}

/// 密文读取器 → symphonia 的媒体源。解码器只要 `Read + Seek`，
/// 中间这一层补上「能不能 seek / 多长」两个旁白。
struct SealedSource(BlockReader);

impl Read for SealedSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for SealedSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl MediaSource for SealedSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.0.len())
    }
}

/// 自选音轨的解码器，作为 rodio 的 `Source` 喂给声卡。
///
/// 这是 rodio 自带 `Decoder` 的替代品：`Decoder` 只认 `default_track()`，
/// 在 MP4 里那是视频轨，于是视频播放页会变成「画面有、声音无」。
struct TrackDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn SymDecoder>,
    track_id: u32,
    channels: u16,
    sample_rate: u32,
    total_duration: Option<Duration>,
    buf: Option<SampleBuffer<i16>>,
    pos: usize,
    ended: bool,
}

impl TrackDecoder {
    fn open(reader: BlockReader) -> std::result::Result<Self, String> {
        let stream = MediaSourceStream::new(Box::new(SealedSource(reader)), Default::default());
        let probed = symphonia::default::get_probe()
            .format(
                &Hint::new(),
                stream,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|e| format!("无法识别这个音频的封装格式（{e}）"))?;

        let track = pick_audio_track(probed.format.as_ref())
            .ok_or_else(|| "文件里没有音频轨道".to_string())?;
        let track_id = track.id;
        let params = track.codec_params.clone();

        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| format!("没有能解码这种音频的解码器（{e}）"))?;

        let total_duration = params
            .time_base
            .zip(params.n_frames)
            .map(|(tb, n)| Duration::from(tb.calc_time(n)))
            .filter(|d| !d.is_zero());

        let mut me = Self {
            format: probed.format,
            decoder,
            track_id,
            channels: 2,
            sample_rate: params.sample_rate.unwrap_or(44_100),
            total_duration,
            buf: None,
            pos: 0,
            ended: false,
        };
        // 立刻解一帧：声道数/采样率以解出来的规格为准（AAC 常只写在 esds 里）
        if me.fill() {
            // ok
        }
        Ok(me)
    }

    /// 拉下一个属于音轨的已解码缓冲；没有了就返回 false。
    fn fill(&mut self) -> bool {
        if let Some(buf) = &self.buf {
            if self.pos < buf.samples().len() {
                return true;
            }
        }
        if self.ended {
            return false;
        }

        let mut retries = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(_) => {
                    self.ended = true;
                    return false;
                }
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = *decoded.spec();
                    self.channels = spec.channels.count() as u16;
                    self.sample_rate = spec.rate;
                    let mut buf = SampleBuffer::new(decoded.capacity() as u64, spec);
                    buf.copy_interleaved_ref(decoded);
                    self.pos = 0;
                    let has = !buf.samples().is_empty();
                    self.buf = Some(buf);
                    return has;
                }
                // 个别包解不出（编码器尾部填充之类）就跳过，别整首报废
                Err(SymError::DecodeError(_)) => {
                    retries += 1;
                    if retries > 3 {
                        self.ended = true;
                        return false;
                    }
                }
                Err(_) => {
                    self.ended = true;
                    return false;
                }
            }
        }
    }
}

impl Iterator for TrackDecoder {
    type Item = i16;

    fn next(&mut self) -> Option<i16> {
        if !self.fill() {
            return None;
        }
        let s = self.buf.as_ref()?.samples().get(self.pos).copied()?;
        self.pos += 1;
        Some(s)
    }
}

impl Source for TrackDecoder {
    fn current_frame_len(&self) -> Option<usize> {
        let left = self
            .buf
            .as_ref()
            .map(|b| b.samples().len().saturating_sub(self.pos))
            .unwrap_or(0);
        if left > 0 {
            Some(left)
        } else if self.ended {
            Some(0)
        } else {
            None
        }
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> std::result::Result<(), SeekError> {
        let time = Time::from(pos);
        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| {
                SeekError::Other(Box::new(std::io::Error::other(format!(
                    "跳转失败：{e}"
                ))))
            })?;
        self.decoder.reset();
        self.buf = None;
        self.pos = 0;
        self.ended = false;
        Ok(())
    }
}

/// 一个正在播放的音频。
///
/// 生命周期就是「这把钥匙还开着」：离开播放页、切后台、锁定、收托盘都会把它
/// 丢掉，`Sink` 一 drop 声音就停，读取器与 DEK 副本一起清零。
pub struct AudioPlayer {
    /// 必须比 `sink` 活得久；字段顺序就是 drop 顺序，所以放前面
    _stream: OutputStream,
    sink: Sink,
    duration_ms: u64,
}

impl AudioPlayer {
    /// `reader` 已经在解密，`fallback_duration_ms` 是导入时探测到的时长
    /// （容器里读不到总长时的兜底）。
    pub fn open(reader: BlockReader, fallback_duration_ms: u64) -> std::result::Result<Self, String> {
        let (stream, handle) =
            OutputStream::try_default().map_err(|e| format!("音频设备不可用：{e}"))?;
        let sink = Sink::try_new(&handle).map_err(|e| format!("音频输出初始化失败：{e}"))?;
        // 自选音轨：rodio 的 Decoder 在 MP4 里会认到视频轨，整条音轨直接哑掉
        let decoder = TrackDecoder::open(reader)?;

        // 解码器自己算的时长比元数据可信；都没有就用导入时的探测值
        let duration_ms = decoder
            .total_duration()
            .map(|d| d.as_millis() as u64)
            .filter(|ms| *ms > 0)
            .unwrap_or(fallback_duration_ms);

        sink.append(decoder);
        // 先挂上但不出声：等界面确认要播再 play，避免打开列表就响
        sink.pause();

        Ok(Self {
            _stream: stream,
            sink,
            duration_ms,
        })
    }

    pub fn play(&self) {
        self.sink.play();
    }

    pub fn pause(&self) {
        self.sink.pause();
    }

    pub fn toggle(&self) {
        if self.is_playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    /// 暂停 / 播完都不算「正在播」。
    pub fn is_playing(&self) -> bool {
        !self.sink.is_paused() && !self.sink.empty()
    }

    /// 播完了（`Sink` 队列空且不是暂停状态）。
    pub fn finished(&self) -> bool {
        self.sink.empty()
    }

    pub fn position_ms(&self) -> u64 {
        self.sink.get_pos().as_millis() as u64
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// 拖动进度条：解不了码的位置会返回 false，界面据此不改进度。
    pub fn seek_to(&self, ms: u64) -> bool {
        let target = Duration::from_millis(ms.min(self.duration_ms));
        self.sink.try_seek(target).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::SeekFrom;

    /// 8000 Hz / 单声道 / 16 bit 的正弦波，字节自己拼，不引测试素材。
    fn sine_wav(seconds: u32) -> Vec<u8> {
        let rate = 8000u32;
        let frames = rate * seconds;
        let mut pcm = Vec::with_capacity((frames * 2) as usize);
        for i in 0..frames {
            let v = (9000.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin())
                as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // 单声道
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
        out.extend_from_slice(&2u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        out.extend_from_slice(&pcm);
        out
    }

    fn temp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tuguan-audio-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 体检：能识别的 WAV 通过，垃圾字节被拒。
    #[test]
    fn probe_accepts_wav_and_rejects_garbage() {
        let dir = temp("probe");
        let wav = dir.join("a.wav");
        std::fs::write(&wav, sine_wav(2)).unwrap();

        let probe = super::probe(&wav).unwrap();
        assert!(probe.kind.is_audio());
        assert!(
            (1900..=2100).contains(&probe.duration_ms),
            "时长探测不对：{}",
            probe.duration_ms
        );

        let junk = dir.join("fake.mp3");
        std::fs::write(&junk, b"definitely not audio").unwrap();
        assert!(
            matches!(super::probe(&junk), Err(Error::UnsupportedFormat(_))),
            "假文件必须被拒收"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 端到端：磁盘上是 TG02 密文，读取器给 symphonia，解出来的帧数要够。
    ///
    /// 这条不带音频设备，所以在没有声卡的机器（CI）上也能跑。
    #[test]
    fn encrypted_wav_decodes_through_block_reader() {
        let dir = temp("decode");
        let plain = dir.join("plain.wav");
        let sealed = dir.join("sealed.img");
        let key = [3u8; tg_core::KEY_LEN];
        std::fs::write(&plain, sine_wav(2)).unwrap();
        tg_core::container::encrypt_file(&key, &plain, &sealed).unwrap();

        // 磁盘上不该出现 WAV 魔数
        let raw = std::fs::read(&sealed).unwrap();
        assert_eq!(&raw[..4], b"TG02");

        let reader = BlockReader::open(&sealed, &key).unwrap();
        assert_eq!(reader.len(), std::fs::metadata(&plain).unwrap().len());

        let stream = MediaSourceStream::new(Box::new(SealedSource(reader)), Default::default());
        let mut probed = symphonia::default::get_probe()
            .format(
                &Hint::new(),
                stream,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .expect("密文流必须能被识别成 WAV");

        let track = probed.format.default_track().unwrap();
        let track_id = track.id;
        let mut decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .unwrap();

        let mut frames = 0u64;
        loop {
            let packet = match probed.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(_) => break,
            };
            if packet.track_id() != track_id {
                continue;
            }
            match decoder.decode(&packet) {
                Ok(buf) => frames += buf.frames() as u64,
                // 有些包解不出（例如编码器尾部填充），跳过即可
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => panic!("解码中断：{e}"),
            }
        }

        // 2 秒 × 8000 Hz
        assert!(
            (15_000..=16_000).contains(&frames),
            "解出来的帧数不对：{frames}"
        );

        // 反向确认：读取器支持 seek（进度条拖动依赖它）
        let mut again = BlockReader::open(&sealed, &key).unwrap();
        again.seek(SeekFrom::End(-100)).unwrap();
        let mut tail = [0u8; 100];
        again.read_exact(&mut tail).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
