//! 临时验证工具（用完即删）：用 Media Foundation 的 SinkWriter 压一个真 MP4。
//!
//! 机器上没有任何视频样本，而「导入 → 密封 → 解密 → MF 解码」这条链必须拿真文件
//! 跑一遍才算数。这里生成 3 秒 320×240 / 30fps 的 H.264（可选 AAC 音轨），画面是
//! 一个从左往右移动的方块，肉眼一看就知道帧在动、没有花屏、没有上下颠倒。
//!
//! 用法：cargo run --example gen_mp4 -- out.mp4 [audio]

use windows::core::{Result, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;

const W: u32 = 320;
const H: u32 = 240;
const FPS: u32 = 30;
const SECS: u32 = 3;
const SAMPLE_RATE: u32 = 44100;
const CHANNELS: u32 = 2;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_else(|| "sample.mp4".into());
    let with_audio = args.iter().any(|a| a == "audio");

    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;

        // 先试带音轨，不行就退回纯视频——不赌 AAC 编码器一定在
        let res = if with_audio {
            build(&path, true).inspect_err(|e| eprintln!("带音轨失败（{e}），退回纯视频"))
        } else {
            Ok(())
        };
        if res.is_err() || !with_audio {
            let _ = std::fs::remove_file(&path);
            build(&path, false)?;
        }

        MFShutdown()?;
        CoUninitialize();
    }

    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    println!("OK {} ({:.1} KB)", path, size as f64 / 1024.0);
    Ok(())
}

unsafe fn build(path: &str, with_audio: bool) -> Result<()> {
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();

    let attrs: IMFAttributes = new_attrs()?;
    attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
    attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;

    let writer: IMFSinkWriter = MFCreateSinkWriterFromURL(
        PCWSTR(wide.as_ptr()),
        None,
        Some(&attrs),
    )?;

    // —— 视频流 ——
    let out_v: IMFMediaType = make_video_type(MFVideoFormat_H264, W, H, FPS)?;
    let vstream = writer.AddStream(&out_v)?;

    let in_v: IMFMediaType = make_video_type(MFVideoFormat_RGB32, W, H, FPS)?;
    // 主要类型必须是 Video（make_video_type 里已经设了），输入用未压缩 RGB32
    writer.SetInputMediaType(vstream, &in_v, None)?;

    // —— 音频流（可选）——
    let astream = if with_audio {
        let out_a: IMFMediaType = MFCreateMediaType()?;
        out_a.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out_a.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out_a.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)?;
        out_a.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
        out_a.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        out_a.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16000)?;
        let idx = writer.AddStream(&out_a)?;

        let in_a: IMFMediaType = MFCreateMediaType()?;
        in_a.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        in_a.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        in_a.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)?;
        in_a.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
        in_a.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        in_a.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, CHANNELS * 2)?;
        in_a.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, SAMPLE_RATE * CHANNELS * 2)?;
        if writer.SetInputMediaType(idx, &in_a, None).is_err() {
            return Err(windows::core::Error::from(windows::core::HRESULT(-1)));
        }
        Some(idx)
    } else {
        None
    };

    writer.BeginWriting()?;

    // —— 视频帧 ——
    let total = SECS * FPS;
    let per_frame = 10_000_000 / FPS as i64;
    for i in 0..total {
        let bgra = paint(i, total);
        let sample = make_sample(&bgra, i as i64 * per_frame, per_frame)?;
        writer.WriteSample(vstream, &sample)?;
    }

    // —— 音频帧（每包 1024 个立体声样本，和 AAC 帧长对齐）——
    if let Some(idx) = astream {
        let per = 10_000_000 / SAMPLE_RATE as i64; // 每个样本 100ns
        let chunk = 1024usize;
        let total_samples = (SECS * SAMPLE_RATE) as usize;
        let mut done = 0usize;
        while done < total_samples {
            let n = chunk.min(total_samples - done);
            let mut pcm = Vec::with_capacity(n * CHANNELS as usize * 2);
            for k in 0..n {
                let t = (done + k) as f32 / SAMPLE_RATE as f32;
                // 440 Hz 正弦，衰减包络避免首尾爆音
                let env = 1.0 - (t / SECS as f32).clamp(0.0, 1.0) * 0.5;
                let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.25 * env;
                let s = (v * i16::MAX as f32) as i16;
                for _ in 0..CHANNELS {
                    pcm.extend_from_slice(&s.to_le_bytes());
                }
            }
            let time = done as i64 * per;
            let dur = n as i64 * per;
            let sample = make_sample(&pcm, time, dur)?;
            writer.WriteSample(idx, &sample)?;
            done += n;
        }
    }

    writer.Finalize()?;
    Ok(())
}

/// 造一个 RGB32 缓冲：整幅暗蓝底 + 一个随时间右移的亮方块。
unsafe fn paint(i: u32, total: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (W * H * 4) as usize];
    let x0 = ((W as f32 - 40.0) * i as f32 / total as f32) as u32;
    // MF 的 RGB32 是 bottom-up（DIB 习惯），所以行序要反过来
    for y in 0..H {
        for x in 0..W {
            let o = (((H - 1 - y) * W + x) * 4) as usize;
            let in_box = (x0..x0 + 40).contains(&x) && (H / 2 - 20..H / 2 + 20).contains(&y);
            // 底色做成渐变，一眼能看出有没有花屏
            let base = (x * 255 / W) as u8 / 2;
            let (b, g, r) = if in_box {
                (60, 240, 255)
            } else {
                (base, 40, 20)
            };
            buf[o] = b;
            buf[o + 1] = g;
            buf[o + 2] = r;
            buf[o + 3] = 255;
        }
    }
    buf
}

unsafe fn make_sample(data: &[u8], time: i64, dur: i64) -> Result<IMFSample> {
    let buf: IMFMediaBuffer = MFCreateMemoryBuffer(data.len() as u32)?;
    let mut ptr = std::ptr::null_mut();
    buf.Lock(&mut ptr, None, None)?;
    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
    buf.Unlock()?;
    buf.SetCurrentLength(data.len() as u32)?;

    let sample: IMFSample = MFCreateSample()?;
    sample.AddBuffer(&buf)?;
    sample.SetSampleTime(time)?;
    sample.SetSampleDuration(dur)?;
    Ok(sample)
}

unsafe fn make_video_type(
    subtype: windows::core::GUID,
    w: u32,
    h: u32,
    fps: u32,
) -> Result<IMFMediaType> {
    let t: IMFMediaType = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    t.SetUINT32(&MF_MT_AVG_BITRATE, 800_000)?;
    t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
    Ok(t)
}

/// `MFCreateAttributes` 要一个 `*mut Option<_>` 的出参，这里包一层免得每次手写。
unsafe fn new_attrs() -> Result<IMFAttributes> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 4)?;
    attrs.ok_or_else(|| windows::core::Error::from(windows::core::HRESULT(-1)))
}
