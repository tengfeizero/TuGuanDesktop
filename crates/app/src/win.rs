//! Windows 原生能力：托盘图标、防截屏、DPAPI 本机凭据、窗口图标。
//!
//! 全部直连 Win32，不引第三方封装库——这个项目对「多一个依赖就多一份攻击面」
//! 比较敏感，这些 API 每个只要几十行绑定代码。
//!
//! 非 Windows 平台提供空实现，保证代码照常编译（其余平台暂不在支持范围内）。

pub mod dpapi;
pub mod tray;

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, SetWindowDisplayAffinity, MB_ICONERROR, MB_OK, WDA_EXCLUDEFROMCAPTURE,
        WDA_MONITOR,
    };

    /// 弹一个原生消息框。
    ///
    /// 程序是 GUI 子系统的，双击启动时没有控制台，`stderr` 写下去等于丢进黑洞：
    /// 崩溃或启动失败必须能让人看见，否则就是窗口一闪、什么都没留下。
    pub fn message_box(title: &str, text: &str) {
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        let (t, b) = (wide(title), wide(text));
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                b.as_ptr(),
                t.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    /// 让窗口从截屏 / 录屏 / 屏幕共享里消失（画面变成一块黑）。
    ///
    /// 优先用 `WDA_EXCLUDEFROMCAPTURE`（Win10 2004+，共享窗口时窗口直接不出现），
    /// 老系统退到 `WDA_MONITOR`（画面为黑）。
    pub fn exclude_from_capture(hwnd: isize) -> bool {
        // 自动化验收要截屏，debug 构建允许显式关掉；release 里这个分支恒为 false。
        if cfg!(debug_assertions) && std::env::var_os("TUGUAN_DEBUG_ALLOW_CAPTURE").is_some() {
            return false;
        }
        let h = hwnd as *mut core::ffi::c_void;
        unsafe {
            if SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE) != 0 {
                return true;
            }
            SetWindowDisplayAffinity(h, WDA_MONITOR) != 0
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn exclude_from_capture(_hwnd: isize) -> bool {
        false
    }

    pub fn message_box(_title: &str, _text: &str) {}
}

pub use imp::{exclude_from_capture, message_box};

/// 从 eframe 的窗口句柄里取出 Win32 `HWND`（Windows 上 `hwnd` 本来就是 `isize`）。
pub fn hwnd_of(frame: &eframe::Frame) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// 图标各档位：`(边长, PNG 字节)`，按边长升序。
///
/// 素材和移动端 `ic_launcher` 同源——同一张 `ic_launcher_foreground.png` 叠在
/// `#000000` 背景上，只是补了启动器会裁出来的圆角。这些 PNG 由
/// `installer/make-icons.py` 预渲染，不是运行时缩放：16/24/32 这类极小尺寸必须
/// 单独提亮 + 锐化，否则花瓣暗部会和黑底糊成一团。`installer/tuguan.ico` 用同
/// 一套参数生成，所以标题栏、托盘、任务栏、安装包长得一样。
const ICON_TIERS: &[(u32, &[u8])] = &[
    (16, include_bytes!("../assets/icon-16.png")),
    (24, include_bytes!("../assets/icon-24.png")),
    (32, include_bytes!("../assets/icon-32.png")),
    (48, include_bytes!("../assets/icon-48.png")),
    (64, include_bytes!("../assets/icon-64.png")),
    (128, include_bytes!("../assets/icon-128.png")),
];

/// 程序图标（RGBA，`size × size`）：移动端那朵玫瑰。
///
/// 取不小于 `size` 的最小档位，再用面积平均缩到目标尺寸；比最大档还大时从 128
/// 放大（这里只会用来喂窗口/托盘图标，实际用不到 128 以上）。
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let (tier, bytes) = ICON_TIERS
        .iter()
        .find(|(s, _)| *s >= size)
        .unwrap_or(&ICON_TIERS[ICON_TIERS.len() - 1]);
    match image::load_from_memory_with_format(bytes, image::ImageFormat::Png) {
        Ok(img) => {
            let rgba = img.into_rgba8();
            resample(rgba.as_raw(), rgba.width(), size)
        }
        // 图标是编译期嵌进去的，解码失败只可能是打包出了错；别让整个窗口起不来。
        Err(e) => {
            log::error!("图标解码失败（档位 {tier}px）：{e}");
            vec![0u8; (size * size * 4) as usize]
        }
    }
}

/// 把 `from × from` 的 RGBA 缩到 `to × to`（面积平均；放大时退化为最近邻）。
fn resample(src: &[u8], from: u32, to: u32) -> Vec<u8> {
    if from == to {
        return src.to_vec();
    }
    let mut out = vec![0u8; (to * to * 4) as usize];
    let ratio = from as f32 / to as f32;
    for y in 0..to {
        let y0 = (y as f32 * ratio) as u32;
        let y1 = (((y + 1) as f32 * ratio).ceil() as u32).clamp(y0 + 1, from);
        for x in 0..to {
            let x0 = (x as f32 * ratio) as u32;
            let x1 = (((x + 1) as f32 * ratio).ceil() as u32).clamp(x0 + 1, from);
            let mut acc = [0u32; 4];
            // x1/y1 用 clamp 保证至少覆盖一个源像素，所以 n 恒 ≥ 1
            let mut n = 0u32;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((sy * from + sx) * 4) as usize;
                    for c in 0..4 {
                        acc[c] += src[i + c] as u32;
                    }
                    n += 1;
                }
            }
            let o = ((y * to + x) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    }
    out
}

/// 把 RGBA 像素做成 Win32 的 `HICON`（托盘用）。
#[cfg(windows)]
pub fn hicon_from_rgba(rgba: &[u8], size: u32) -> Option<isize> {
    use windows_sys::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HGDIOBJ,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: size as i32,
        // 顶部向下的 32bpp DIB 用负高度表示
        biHeight: -(size as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };

    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    unsafe {
        let color = CreateDIBSection(
            std::ptr::null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if color.is_null() {
            return None;
        }
        // DIB 是 BGRA（预乘 alpha），我们只有非预乘 RGBA，这里手工换序 + 预乘
        let dst = bits as *mut u8;
        for i in 0..(size * size) as usize {
            let r = rgba[i * 4] as u32;
            let g = rgba[i * 4 + 1] as u32;
            let b = rgba[i * 4 + 2] as u32;
            let a = rgba[i * 4 + 3] as u32;
            let pm = |c: u32| ((c * a + 127) / 255) as u8;
            *dst.add(i * 4) = pm(b);
            *dst.add(i * 4 + 1) = pm(g);
            *dst.add(i * 4 + 2) = pm(r);
            *dst.add(i * 4 + 3) = a as u8;
        }

        // AND 掩码：全 0（不透明由 alpha 通道负责），但必须存在
        let mask_bits = vec![0u8; ((size * size) / 8) as usize];
        let mask = CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            mask_bits.as_ptr() as *const core::ffi::c_void,
        );

        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info);

        // 位图已经烤进图标里了，句柄可以释放
        let _ = windows_sys::Win32::Graphics::Gdi::DeleteObject(color as HGDIOBJ);
        let _ = windows_sys::Win32::Graphics::Gdi::DeleteObject(mask as HGDIOBJ);

        if icon.is_null() {
            None
        } else {
            Some(icon as isize)
        }
    }
}

#[cfg(not(windows))]
pub fn hicon_from_rgba(_rgba: &[u8], _size: u32) -> Option<isize> {
    None
}
