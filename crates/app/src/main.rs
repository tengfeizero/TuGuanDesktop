mod app;
mod jobs;
mod theme;
mod ui;
mod win;

use eframe::egui;

fn main() -> eframe::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let root = tg_core::Repository::root_of_default();
    log::info!("图库目录：{}", root.display());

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
