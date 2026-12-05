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
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR,
    };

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
}

pub use imp::exclude_from_capture;

/// 从 eframe 的窗口句柄里取出 Win32 `HWND`（Windows 上 `hwnd` 本来就是 `isize`）。
pub fn hwnd_of(frame: &eframe::Frame) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// 程序图标（RGBA，`size × size`）：绿底圆角方块 + 白色钥匙孔。
///
/// 自己画而不是塞一张 PNG，是为了让托盘、任务栏、安装包（`installer/tuguan.ico`
/// 用同一套几何生成）看起来是同一个东西，也省掉一个图标解码依赖。
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let n = size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let radius = n * 0.22;
    let cx = n * 0.5;
    let head_cy = n * 0.36;
    let head_r = n * 0.15;
    let stem_top = head_cy + head_r * 0.55;
    let stem_bot = n * 0.72;
    let (w_top, w_bot) = (n * 0.055, n * 0.115);

    for y in 0..size {
        for x in 0..size {
            // 2x2 超采样，把圆角和钥匙孔的边缘磨平
            let mut body: f32 = 0.0;
            let mut key: f32 = 0.0;
            for sy in 0..2 {
                for sx in 0..2 {
                    let px = x as f32 + 0.25 + sx as f32 * 0.5;
                    let py = y as f32 + 0.25 + sy as f32 * 0.5;
                    if in_round_rect(px, py, n, radius) {
                        body += 1.0;
                    }
                    let dx = px - cx;
                    let dy = py - head_cy;
                    let mut inside = dx * dx + dy * dy <= head_r * head_r;
                    if !inside && py >= stem_top && py <= stem_bot {
                        // 钥匙孔下半段：上窄下宽的小梯形
                        let t = (py - stem_top) / (stem_bot - stem_top).max(1e-6);
                        inside = dx.abs() <= w_top + (w_bot - w_top) * t;
                    }
                    if inside {
                        key += 1.0;
                    }
                }
            }
            let cov = body / 4.0;
            let key_cov = (key / 4.0).min(cov);
            let a = (cov * 255.0) as u8;
            // #07C160 底，钥匙孔纯白
            let green = [7.0, 193.0, 96.0];
            let t = if cov > 0.0 { key_cov / cov } else { 0.0 };
            out.push((green[0] * (1.0 - t) + 255.0 * t) as u8);
            out.push((green[1] * (1.0 - t) + 255.0 * t) as u8);
            out.push((green[2] * (1.0 - t) + 255.0 * t) as u8);
            out.push(a);
        }
    }
    out
}

fn in_round_rect(x: f32, y: f32, n: f32, r: f32) -> bool {
    if x < 0.0 || y < 0.0 || x > n || y > n {
        return false;
    }
    let (cx, cy) = (
        x.clamp(r, n - r),
        y.clamp(r, n - r),
    );
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= r * r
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
