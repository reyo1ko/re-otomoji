#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    let opt = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("re-otomoji")
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native("re-otomoji", opt, Box::new(|cc| Ok(Box::new(re_otomoji::app::App::new(&cc.egui_ctx, re_otomoji::store::Store::open()?)?))))
}
