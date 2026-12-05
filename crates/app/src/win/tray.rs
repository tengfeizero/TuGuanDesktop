//! 托盘图标与右键菜单（Shell_NotifyIcon）。
//!
//! 为什么自己写而不引 `tray-icon`：这点需求只要一个隐藏窗口 + 一个回调消息，
//! 自己写的好处是**不额外依赖 winit 的事件循环集成**，也不会因为第三方库的
//! 版本变动影响托盘这种边缘功能。
//!
//! 线程模型：托盘跑在自己的线程里（有自己的消息循环），跟 egui 之间用两个
//! channel 通信：
//!
//! * `cmd_tx`：托盘 → 界面（打开 / 锁定 / 退出）
//! * `msg_tx`：界面 → 托盘（改提示文字、弹气泡）
//!
//! 界面侧不碰任何窗口句柄，避免跨线程动 UI 对象。

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

/// 托盘菜单动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCmd {
    Show,
    Lock,
    Quit,
}

/// 界面发给托盘的指令。
enum TrayMsg {
    Tip(String),
    Balloon(String, String),
}

/// 界面手里的托盘句柄。掉线（Drop）时把图标移除，不留残影。
pub struct TrayHandle {
    hwnd: isize,
    tx: Sender<TrayMsg>,
}

impl TrayHandle {
    /// 更新鼠标悬停时的提示文字。
    pub fn set_tip(&self, text: impl Into<String>) {
        if self.tx.send(TrayMsg::Tip(text.into())).is_ok() {
            self.wake();
        }
    }

    /// 弹一条气泡通知（用于「已最小化到托盘」这类需要告知的动作）。
    pub fn balloon(&self, title: impl Into<String>, body: impl Into<String>) {
        if self.tx.send(TrayMsg::Balloon(title.into(), body.into())).is_ok() {
            self.wake();
        }
    }

    fn wake(&self) {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                self.hwnd as *mut core::ffi::c_void,
                WM_WAKE,
                0,
                0,
            );
        }
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            // 让托盘线程自己 NIM_DELETE 并退出消息循环
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                self.hwnd as *mut core::ffi::c_void,
                WM_CLOSE,
                0,
                0,
            );
        }
    }
}

#[cfg(windows)]
const WM_TRAY: u32 = 0x8000 + 1; // WM_APP + 1
#[cfg(windows)]
const WM_WAKE: u32 = 0x8000 + 2;
#[cfg(windows)]
const WM_CLOSE: u32 = 0x0010;

/// 托盘线程与窗口过程共享的状态。整个进程只有一个托盘，用静态变量最省事。
struct Shared {
    cmd_tx: Mutex<Sender<TrayCmd>>,
    msg_rx: Mutex<Receiver<TrayMsg>>,
    ctx: egui::Context,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

/// 起托盘线程。返回托盘句柄与「托盘动作」的接收端。
///
/// 重复调用返回 `None`（进程内只允许一个托盘）。
#[cfg(windows)]
pub fn spawn(tip: &str, ctx: egui::Context) -> Option<(TrayHandle, Receiver<TrayCmd>)> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, LoadCursorW, RegisterClassW,
        TranslateMessage, CS_OWNDC, CW_USEDEFAULT, IDC_ARROW, MSG, WNDCLASSW, WS_OVERLAPPED,
    };

    if SHARED.get().is_some() {
        return None;
    }

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    // 通知区按 SM_CXSMICON 显示（100% DPI 是 16px，150% 是 24px）。照这个尺寸
    // 造 HICON，用的是预渲染并单独调过的小尺寸；给 32 让系统缩下去会把细节抹平。
    let tray_size = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows_sys::Win32::UI::WindowsAndMessaging::SM_CXSMICON,
        )
    }
    .clamp(16, 64) as u32;
    let icon = super::hicon_from_rgba(&super::icon_rgba(tray_size), tray_size).unwrap_or(0);
    if icon == 0 {
        // HICON 没造出来的话通知区会留一个看不见的空位，比没人发现更糟
        log::error!("托盘图标 HICON 创建失败");
    }

    let shared = Shared {
        cmd_tx: Mutex::new(cmd_tx),
        msg_rx: Mutex::new(msg_rx),
        ctx,
    };
    if SHARED.set(shared).is_err() {
        return None;
    }

    let class_name: Vec<u16> = "TuGuanTrayWnd\0".encode_utf16().collect();
    let window_name: Vec<u16> = "TuGuanTray\0".encode_utf16().collect();
    let tip = tip.to_owned();

    // 窗口必须建在托盘自己的线程里，消息循环也在这个线程
    let (hwnd_tx, hwnd_rx) = mpsc::channel::<isize>();
    std::thread::Builder::new()
        .name("tuguan-tray".into())
        .spawn(move || unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                style: CS_OWNDC,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: icon as *mut core::ffi::c_void,
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                window_name.as_ptr(),
                WS_OVERLAPPED,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                log::error!("托盘窗口创建失败");
                let _ = hwnd_tx.send(0);
                return;
            }

            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = icon as *mut core::ffi::c_void;
            write_wide(&mut nid.szTip, &tip);
            if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                log::error!("Shell_NotifyIconW(NIM_ADD) 失败");
            } else {
                log::info!("托盘图标已注册（HICON {icon}）");
            }

            let _ = hwnd_tx.send(hwnd as isize);

            let mut msg: MSG = std::mem::zeroed();
            loop {
                let r = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                if r <= 0 {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if icon != 0 {
                windows_sys::Win32::Graphics::Gdi::DeleteObject(icon as *mut core::ffi::c_void);
            }
        })
        .ok()?;

    let hwnd = hwnd_rx.recv().ok()?;
    if hwnd == 0 {
        return None;
    }
    Some((TrayHandle { hwnd, tx: msg_tx }, cmd_rx))
}

#[cfg(windows)]
unsafe extern "system" fn wnd_proc(
    hwnd: *mut core::ffi::c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::DefWindowProcW;

    match msg {
        WM_TRAY => {
            // lParam 低 16 位是鼠标消息
            match (lparam as u32) & 0xffff {
                0x0202 | 0x0203 | 0x0400 => send_cmd(TrayCmd::Show), // LBUTTONUP / DBLCLK / NIN_SELECT
                0x0205 | 0x007b => popup_menu(hwnd),                // RBUTTONUP / CONTEXTMENU
                _ => {}
            }
            0
        }
        WM_WAKE => {
            drain_messages(hwnd);
            0
        }
        0x0111 => {
            // WM_COMMAND：菜单项
            match wparam & 0xffff {
                1 => send_cmd(TrayCmd::Show),
                2 => send_cmd(TrayCmd::Lock),
                3 => send_cmd(TrayCmd::Quit),
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            shell_delete(hwnd);
            0
        }
        0x0002 => {
            // WM_DESTROY
            windows_sys::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(windows)]
fn send_cmd(cmd: TrayCmd) {
    if let Some(s) = SHARED.get() {
        if let Ok(tx) = s.cmd_tx.lock() {
            let _ = tx.send(cmd);
        }
        // 托盘可能是在窗口隐藏时被点的，主动叫醒 egui 去取这条命令
        s.ctx.request_repaint();
    }
}

#[cfg(windows)]
fn drain_messages(hwnd: *mut core::ffi::c_void) {
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW,
    };

    let Some(shared) = SHARED.get() else { return };
    let Ok(rx) = shared.msg_rx.lock() else { return };
    while let Ok(m) = rx.try_recv() {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        match m {
            TrayMsg::Tip(text) => {
                nid.uFlags = NIF_TIP;
                write_wide(&mut nid.szTip, &text);
            }
            TrayMsg::Balloon(title, body) => {
                nid.uFlags = NIF_INFO;
                write_wide(&mut nid.szInfoTitle, &title);
                write_wide(&mut nid.szInfo, &body);
                nid.dwInfoFlags = NIIF_INFO;
                // 提示停留时长，单位毫秒；匿名 union 只能裸赋
                nid.Anonymous.uTimeout = 6000;
            }
        }
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

#[cfg(windows)]
fn popup_menu(hwnd: *mut core::ffi::c_void) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, PostMessageW, SetForegroundWindow,
        TrackPopupMenu, MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON,
    };

    let open: Vec<u16> = "打开图管\0".encode_utf16().collect();
    let lock: Vec<u16> = "锁定\0".encode_utf16().collect();
    let quit: Vec<u16> = "退出\0".encode_utf16().collect();

    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, 1, open.as_ptr());
        AppendMenuW(menu, MF_STRING, 2, lock.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, 3, quit.as_ptr());

        // 托盘菜单的经典坑：不先抢前台，点空白处菜单不会消失
        SetForegroundWindow(hwnd);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, 0, 0, 0);
        DestroyMenu(menu);
    }
}

#[cfg(windows)]
fn shell_delete(hwnd: *mut core::ffi::c_void) {
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIM_DELETE, NOTIFYICONDATAW};
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;

    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        Shell_NotifyIconW(NIM_DELETE, &nid);
        DestroyWindow(hwnd);
    }
}

#[cfg(windows)]
fn write_wide(dst: &mut [u16], text: &str) {
    let mut n = 0;
    for c in text.encode_utf16() {
        if n >= dst.len() - 1 {
            break;
        }
        dst[n] = c;
        n += 1;
    }
    dst[n] = 0;
}

/// 非 Windows：没有托盘，返回空，界面逻辑照常。
#[cfg(not(windows))]
pub fn spawn(_tip: &str, _ctx: egui::Context) -> Option<(TrayHandle, Receiver<TrayCmd>)> {
    None
}
