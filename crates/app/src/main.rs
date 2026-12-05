mod app;
mod jobs;
mod theme;
mod ui;

use eframe::egui;

fn main() -> eframe::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let root = tg_core::Repository::root_of_default();
    log::info!("图库目录：{}", root.display());

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 740.0])
            .with_min_inner_size([820.0, 560.0])
            .with_title("图管"),
        ..Default::default()
    };

    eframe::run_native(
        "图管",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, root)))),
    )
}
