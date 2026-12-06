// 必须有这一行：Rust 默认把 exe 链接成 console 子系统（PE 头里 subsystem=3），
// Windows 启动时会先分配一个控制台窗口——就是那个黑窗口，日志也被它吞进去。
// 声明 windows 子系统后链接成 GUI（subsystem=2），双击不再闪出黑框。
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod jobs;
mod media;
mod theme;
mod ui;
mod win;

use eframe::egui;
use std::io::Write;
use std::path::{Path, PathBuf};

fn main() -> eframe::Result<()> {
    let root = tg_core::Repository::root_of_default();
    let log_path = init_logging(&root);
    install_panic_hook(&log_path);

    log::info!("图管启动，图库目录：{}", root.display());

    // 图标和移动端同一朵玫瑰，托盘和任务栏共用同一份像素
    let icon = win::icon_rgba(64);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 740.0])
            .with_min_inner_size([820.0, 560.0])
            .with_title("图管")
            .with_icon(egui::IconData {
                rgba: icon,
                width: 64,
                height: 64,
            }),
        ..Default::default()
    };

    eframe::run_native(
        "图管",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, root)))),
    )
}

/// 日志同时写到 `stderr` 和 `<图库>/logs/tuguan.log`。
///
/// GUI 子系统没有控制台，双击启动时 `stderr` 写下去等于丢进黑洞；从终端启动
/// 又能直接在屏幕上看到。文件超过 1 MiB 就滚一份 `tuguan.log.1`，只留上一轮。
fn init_logging(root: &Path) -> PathBuf {
    let dir = root.join("logs");
    let path = dir.join("tuguan.log");
    let opened = (|| -> std::io::Result<std::fs::File> {
        std::fs::create_dir_all(&dir)?;
        if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1 << 20 {
            let _ = std::fs::rename(&path, dir.join("tuguan.log.1"));
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
    })();

    let (target, err): (Box<dyn Write + Send>, _) = match opened {
        Ok(file) => (
            Box::new(Tee {
                stderr: std::io::stderr(),
                file,
            }),
            None,
        ),
        Err(e) => (Box::new(std::io::stderr()), Some(e)),
    };

    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"));
    // Vulkan loader 会把别的软件残留的层 JSON（Steam 之类）当 ERROR 打出来，跟
    // 图管没关系，双击运行时却能把日志刷满。只有没人显式给 RUST_LOG 时才静音，
    // 想排查图形问题就 `RUST_LOG=wgpu_hal=info`，这里不拦。
    if std::env::var_os("RUST_LOG").is_none() {
        for m in ["wgpu_hal", "wgpu_core", "naga"] {
            builder.filter_module(m, log::LevelFilter::Off);
        }
    }
    builder.target(env_logger::Target::Pipe(target)).init();

    if let Some(e) = err {
        log::warn!("日志文件不可用（{}）：{e}，只输出到 stderr", path.display());
    }
    path
}

struct Tee {
    stderr: std::io::Stderr,
    file: std::fs::File,
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // 两侧各自尽力而为：双击启动时 stderr 无效，日志仍要留在文件里
        let _ = self.stderr.write_all(buf);
        let _ = self.file.write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = self.stderr.flush();
        self.file.flush()
    }
}

/// 崩溃兜底：写日志 + 弹原生提示框。
///
/// 没有控制台的进程 panic 后就是窗口凭空消失，用户拿不到任何线索，也没法反馈。
fn install_panic_hook(log_path: &Path) {
    let hint = log_path.display().to_string();
    std::panic::set_hook(Box::new(move |info| {
        let detail: String = info.to_string().chars().take(1200).collect();
        let text = format!("图管遇到内部错误，即将退出。\n\n{detail}\n\n日志：{hint}");
        log::error!("{text}");
        win::message_box("图管已停止", &text);
    }));
}
