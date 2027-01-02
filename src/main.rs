#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let opt = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("re-otomoji")
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };
    let r = eframe::run_native("re-otomoji", opt, Box::new(|cc| Ok(Box::new(re_otomoji::app::App::new(&cc.egui_ctx, re_otomoji::store::Store::open()?)?))));
    // コンソールがないため、何も出さずに終わると利用者には理由が分からない。
    if let Err(e) = r {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("re-otomoji")
            .set_description(format!("アプリを起動できません。\n\n{e}"))
            .show();
        std::process::exit(1);
    }
}
