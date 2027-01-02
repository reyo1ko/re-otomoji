//! 画面。会議の状態を持ち、録音・認識(engine)とClaude(claude)からの結果を受け取って表示する。
use crate::{
    audio::{self, DeviceInfo},
    claude::{Analyzer, MODELS, Request},
    engine::{Command, Engine, Event, Options, Recognizers},
    minutes,
    model::{Action, Decision, Meeting, Question, Source, SpeakerId, TopicStatus, clock},
    models::Models,
    secret,
    store::{Mode, Settings, Store, Theme},
};
use anyhow::Result;
use crossbeam_channel::{Receiver, bounded};
use eframe::egui::{self, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Stroke, TextEdit, Ui, vec2};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

const AUTOSAVE: Duration = Duration::from_secs(5);
/// 会議中に一度に描画する発言数。長い会議でも画面が重くならないようにする。
const VISIBLE: usize = 200;

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Setup,
    Live,
    /// 停止後、残りの音声を処理している。
    Ending,
    Ended,
}

enum Dialog {
    Speaker { id: SpeakerId, name: String },
    Consent,
    Key(zeroize::Zeroizing<String>),
    Discard { quit: bool },
    Quit,
}

type Loaded = (Arc<Models>, Arc<Recognizers>);

pub struct App {
    store: Store,
    settings: Settings,
    saved_settings: String,
    loading: Option<Receiver<Result<Loaded>>>,
    rec: Option<Loaded>,
    mics: Vec<DeviceInfo>,
    outs: Vec<DeviceInfo>,
    phase: Phase,
    meeting: Meeting,
    /// 前回保存されなかった会議。
    recovery: Vec<Meeting>,
    /// まとめた話者 (元→先)。まとめる前に認識が始まっていた発言にも当てはめる。
    merged: BTreeMap<SpeakerId, SpeakerId>,
    engine: Option<Engine>,
    started: Instant,
    partial: [(u64, String); 2],
    device_status: [Option<String>; 2],
    analyzer: Analyzer,
    has_key: bool,
    generation: u64,
    inflight: bool,
    want_final: bool,
    /// 前回の依頼以降に増えた文字数。
    fresh: usize,
    next_request: Instant,
    failures: u32,
    claude_error: Option<(String, bool)>,
    dirty: bool,
    unsaved: bool,
    last_autosave: Instant,
    show_all: bool,
    /// 発言ごとの表示の高さ(番号→幅, 高さ)。画面の外の発言は描かずに場所だけ空ける。
    heights: HashMap<u64, (f32, f32)>,
    dialog: Option<Dialog>,
    notice: Option<(String, bool)>,
    saved_path: Option<PathBuf>,
    quitting: bool,
}

struct Palette {
    accent: Color32,
    soft: Color32,
    sub: Color32,
    line: Color32,
    warn: Color32,
    rec: Color32,
}

fn palette(ui: &Ui) -> Palette {
    if ui.visuals().dark_mode {
        Palette {
            accent: Color32::from_rgb(98, 196, 182),
            soft: Color32::from_rgb(28, 52, 50),
            sub: Color32::from_rgb(154, 165, 175),
            line: Color32::from_rgb(58, 67, 75),
            warn: Color32::from_rgb(240, 180, 90),
            rec: Color32::from_rgb(240, 100, 95),
        }
    } else {
        Palette {
            accent: Color32::from_rgb(11, 107, 97),
            soft: Color32::from_rgb(226, 242, 239),
            sub: Color32::from_rgb(91, 101, 112),
            line: Color32::from_rgb(217, 222, 227),
            warn: Color32::from_rgb(154, 88, 0),
            rec: Color32::from_rgb(196, 48, 43),
        }
    }
}

/// Windowsに入っている日本語フォントを使う。フォントの再配布を避けるため同梱しない。
fn install_fonts(ctx: &egui::Context) {
    let dir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| "C:\\Windows".into()).join("Fonts");
    // (ファイル, 書体番号)。BIZ UDPゴシック、游ゴシック、メイリオの順に探す。
    for (f, index) in [("BIZ-UDGothicR.ttc", 1), ("YuGothM.ttc", 1), ("meiryo.ttc", 2)] {
        if let Ok(b) = std::fs::read(dir.join(f)) {
            let mut d = egui::FontDefinitions::default();
            d.font_data.insert("jp".into(), Arc::new(egui::FontData { index, ..egui::FontData::from_owned(b) }));
            for v in d.families.values_mut() {
                v.insert(0, "jp".into());
            }
            ctx.set_fonts(d);
            return;
        }
    }
}

fn install_style(ctx: &egui::Context) {
    use egui::TextStyle::*;
    ctx.all_styles_mut(|s| {
        s.text_styles = [(Heading, 21.0), (Body, 15.0), (Button, 15.0), (Small, 12.5), (Monospace, 14.0)]
            .map(|(t, z)| (t, FontId::proportional(z)))
            .into();
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        for w in [&mut s.visuals.widgets.inactive, &mut s.visuals.widgets.hovered, &mut s.visuals.widgets.active, &mut s.visuals.widgets.open] {
            w.corner_radius = CornerRadius::same(6);
        }
    });
}

impl App {
    pub fn new(ctx: &egui::Context, store: Store) -> Result<Self> {
        install_fonts(ctx);
        install_style(ctx);
        let settings = store.settings();
        let (tx, rx) = bounded(1);
        let c = ctx.clone();
        std::thread::spawn(move || {
            let load = || -> Result<Loaded> {
                let m = Models::locate()?;
                m.verify()?;
                let r = Recognizers::load(&m, threads())?;
                Ok((Arc::new(m), Arc::new(r)))
            };
            let _ = tx.send(load());
            c.request_repaint();
        });
        let c = ctx.clone();
        let now = Instant::now();
        let mut app = Self {
            recovery: store.load_recoveries(),
            merged: Default::default(),
            saved_settings: serde_json::to_string(&settings)?,
            store,
            settings,
            loading: Some(rx),
            rec: None,
            mics: vec![],
            outs: vec![],
            phase: Phase::Setup,
            meeting: Meeting::new(),
            engine: None,
            started: now,
            partial: Default::default(),
            device_status: Default::default(),
            analyzer: Analyzer::spawn(move || c.request_repaint()),
            has_key: secret::load().is_some(),
            generation: 0,
            inflight: false,
            want_final: false,
            fresh: 0,
            next_request: now,
            failures: 0,
            claude_error: None,
            dirty: false,
            unsaved: false,
            last_autosave: now,
            show_all: false,
            heights: Default::default(),
            dialog: None,
            notice: None,
            saved_path: None,
            quitting: false,
        };
        app.refresh_devices();
        app.apply_level(ctx);
        app.apply_theme(ctx);
        Ok(app)
    }

    fn refresh_devices(&mut self) {
        self.mics = audio::devices(Source::Mic).unwrap_or_default();
        self.outs = audio::devices(Source::Pc).unwrap_or_default();
    }

    fn apply_level(&self, ctx: &egui::Context) {
        let l = if self.settings.always_on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(l));
    }

    /// 画面とウィンドウ枠の色。Windowsの設定には従わず、利用者の選択に合わせる。
    fn apply_theme(&self, ctx: &egui::Context) {
        let (t, w) = match self.settings.theme {
            Theme::Light => (egui::Theme::Light, egui::SystemTheme::Light),
            Theme::Dark => (egui::Theme::Dark, egui::SystemTheme::Dark),
        };
        if ctx.theme() != t || ctx.options(|o| o.theme_preference) != t.into() {
            ctx.set_theme(t);
            ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(w));
        }
    }

    fn theme_ui(&mut self, ui: &mut Ui) {
        let (next, label) = match self.settings.theme {
            Theme::Light => (Theme::Dark, "ダークにする"),
            Theme::Dark => (Theme::Light, "ホワイトにする"),
        };
        if ui.button(label).on_hover_text("画面の色を切り替えます").clicked() {
            self.settings.theme = next;
            self.apply_theme(ui.ctx());
        }
    }

    fn resolve(&self, mut id: SpeakerId) -> SpeakerId {
        while let Some(to) = self.merged.get(&id) {
            id = *to;
        }
        id
    }

    fn merge(&mut self, from: SpeakerId, to: SpeakerId) {
        let (from, to) = (self.resolve(from), self.resolve(to));
        if from != to {
            self.merged.insert(from, to);
            self.meeting.merge_speaker(from, to);
            self.touch();
        }
    }

    // ---- 会議の進行 ----

    fn start(&mut self, ctx: &egui::Context) {
        let Some((models, rec)) = self.rec.clone() else { return };
        self.refresh_devices();
        let online = self.settings.mode == Mode::Online;
        let opt = Options {
            mic: Some(connected(&self.settings.mic, &self.mics)),
            pc: online.then(|| connected(&self.settings.pc, &self.outs)),
            split_mic: !online || self.settings.split_mic,
            max_speakers: self.settings.max_speakers,
            threads: threads(),
        };
        let ctx = ctx.clone();
        match Engine::start(models, rec, opt, move || ctx.request_repaint()) {
            Ok(e) => {
                self.reset_meeting();
                self.engine = Some(e);
                self.started = Instant::now();
                self.phase = Phase::Live;
            }
            Err(e) => self.notice = Some((format!("録音を開始できません: {e}"), true)),
        }
    }

    fn reset_meeting(&mut self) {
        self.meeting = Meeting::new();
        self.generation += 1;
        self.analyzer.current.store(self.generation, Relaxed);
        self.merged.clear();
        self.partial = Default::default();
        self.device_status = Default::default();
        self.fresh = 0;
        self.failures = 0;
        self.inflight = false;
        self.want_final = false;
        self.next_request = Instant::now() + Duration::from_secs(self.settings.interval_secs.min(20));
        self.claude_error = None;
        self.dirty = false;
        self.unsaved = false;
        self.show_all = false;
        self.heights.clear();
        self.notice = None;
        self.saved_path = None;
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.unsaved = true;
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(r) = self.loading.as_ref().and_then(|l| l.try_recv().ok()) {
            self.loading = None;
            match r {
                Ok(v) => self.rec = Some(v),
                Err(e) => self.notice = Some((format!("{e:#}"), true)),
            }
        }
        let events: Vec<Event> = self.engine.as_ref().map(|e| e.events.try_iter().collect()).unwrap_or_default();
        for e in events {
            match e {
                Event::Partial { source, start_ms, text } => self.partial[source as usize] = (start_ms, text),
                Event::Final(mut u) => {
                    u.speaker = self.resolve(u.speaker);
                    self.fresh += u.text.chars().count();
                    self.meeting.insert(u);
                    self.touch();
                }
                Event::Retract(id) => {
                    self.meeting.utterances.retain(|u| u.id != id);
                    self.touch();
                }
                Event::Merge(a, b) => self.merge(a, b),
                Event::Status(s, t) => self.device_status[s as usize] = t,
                Event::Fatal(t) => self.notice = Some((t, true)),
                Event::Finished => self.finished(),
            }
        }
        if self.engine.as_ref().is_some_and(|e| e.is_dead()) {
            self.finished();
            self.notice = Some(("文字起こしが途中で止まったため、会議を終了しました。ここまでの内容は保存できます。".into(), true));
        }
        let generation = self.generation;
        let replies: Vec<_> = self.analyzer.replies.try_iter().filter(|r| r.generation == generation).collect();
        for r in replies {
            self.inflight = false;
            match r.result {
                Ok(a) => {
                    self.failures = 0;
                    self.claude_error = None;
                    self.next_request = Instant::now() + Duration::from_secs(self.settings.interval_secs);
                    self.meeting.apply_analysis(a);
                    self.touch();
                }
                Err(f) => {
                    self.failures += 1;
                    let wait = (self.settings.interval_secs << self.failures.min(4)).min(300).max(self.settings.interval_secs);
                    self.next_request = Instant::now() + Duration::from_secs(wait);
                    self.fresh = self.fresh.max(1);
                    // 仕上げは利用者が待っているので、自動では繰り返さず再実行ボタンに任せる。
                    self.claude_error = Some((f.message, f.retry && !r.last));
                }
            }
        }
        self.maybe_request();
        if self.dirty && self.last_autosave.elapsed() > AUTOSAVE {
            self.last_autosave = Instant::now();
            self.dirty = false;
            if let Err(e) = self.store.save_recovery(&self.meeting) {
                self.notice = Some((format!("自動保存に失敗しました: {e}"), true));
            }
        }
        let now = serde_json::to_string(&self.settings).unwrap_or_default();
        if now != self.saved_settings && self.store.save_settings(&self.settings).is_ok() {
            self.saved_settings = now;
        }
        match self.phase {
            Phase::Live | Phase::Ending => ctx.request_repaint_after(Duration::from_millis(200)),
            // 自動保存のためだけに起きる。
            Phase::Ended => ctx.request_repaint_after(Duration::from_secs(1)),
            Phase::Setup => {}
        }
    }

    fn claude_on(&self) -> bool {
        self.settings.claude && self.has_key
    }

    fn maybe_request(&mut self) {
        if !self.claude_on() || self.inflight || self.meeting.utterances.is_empty() {
            return;
        }
        let blocked = self.claude_error.as_ref().is_some_and(|e| !e.1);
        let live = self.phase == Phase::Live && self.fresh > 0 && !blocked && Instant::now() >= self.next_request;
        let last = self.phase == Phase::Ended && self.want_final;
        if live || last {
            self.request(last);
        }
    }

    fn request(&mut self, last: bool) {
        let Some(key) = secret::load() else {
            self.has_key = false;
            return;
        };
        self.inflight = true;
        self.fresh = 0;
        self.want_final = false;
        self.claude_error = None;
        let _ = self.analyzer.requests.send(Request {
            key,
            model: self.settings.claude_model.clone(),
            meeting: self.meeting.clone(),
            generation: self.generation,
            last,
        });
    }

    fn end(&mut self) {
        if let Some(e) = &self.engine {
            e.stop();
            self.phase = Phase::Ending;
        }
    }

    fn finished(&mut self) {
        self.engine = None;
        self.partial = Default::default();
        self.device_status = Default::default();
        self.meeting.ended_at = Some(chrono::Local::now());
        self.phase = Phase::Ended;
        self.want_final = true;
        self.show_all = true;
        if matches!(self.dialog, Some(Dialog::Quit)) {
            self.dialog = None;
        }
    }

    fn save_minutes(&mut self) -> bool {
        match minutes::save(&self.meeting, &self.settings.output_dir) {
            Ok(p) => {
                self.saved_path = Some(p);
                self.unsaved = false;
                self.dirty = false;
                if let Err(e) = self.store.clear_recovery(&self.meeting) {
                    self.notice = Some((format!("自動保存データを消せませんでした: {e}"), true));
                }
                true
            }
            Err(e) => {
                self.notice = Some((format!("議事録を保存できません: {e}"), true));
                false
            }
        }
    }

    fn open(&mut self, p: &std::path::Path) {
        if !shell_open(p) {
            self.notice = Some((format!("開けませんでした: {}", p.display()), true));
        }
    }

    fn discard(&mut self) {
        self.dirty = false;
        self.unsaved = false;
        let _ = self.store.clear_recovery(&self.meeting);
        self.reset_meeting();
        self.phase = Phase::Setup;
        self.refresh_devices();
    }

    // ---- 準備画面 ----

    fn setup_ui(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let w = ui.available_width().min(680.0);
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - w) / 2.0);
                ui.vertical(|ui| {
                    ui.set_width(w);
                    ui.add_space(20.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("会議をはじめる").size(26.0).strong());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.theme_ui(ui));
                    });
                    ui.add_space(8.0);
                    self.recovery_ui(ui, &p);
                    self.device_ui(ui, &p);
                    ui.add_space(12.0);
                    self.claude_ui(ui, &p);
                    ui.add_space(12.0);
                    section(ui, &p, "議事録の保存先");
                    ui.horizontal(|ui| {
                        if ui.button("変更").clicked()
                            && let Some(d) = rfd::FileDialog::new().set_directory(&self.settings.output_dir).pick_folder()
                        {
                            self.settings.output_dir = d;
                        }
                        ui.add(egui::Label::new(self.settings.output_dir.display().to_string()).truncate());
                    });
                    ui.add_space(20.0);
                });
            });
        });
    }

    fn start_ui(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        ui.vertical_centered(|ui| {
            ui.add_space(10.0);
            let ready = self.rec.is_some();
            let text = if ready || self.loading.is_none() { "録音をはじめる" } else { "音声モデルを準備しています…" };
            let b = egui::Button::new(RichText::new(text).size(17.0).color(on_accent(ui))).fill(p.accent).min_size(vec2(320.0, 44.0));
            if ui.add_enabled(ready, b).clicked() {
                self.start(ui.ctx());
            }
            ui.label(RichText::new("録音と文字起こしを行うことを、参加者に伝えてから始めてください。").small().color(p.sub));
            ui.add_space(6.0);
        });
    }

    fn recovery_ui(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(m) = self.recovery.last() else { return };
        let text = format!("保存していない会議があります({}、発言{}件)", m.started_at.format("%m/%d %H:%M"), m.utterances.len());
        egui::Frame::new().fill(p.soft).corner_radius(8).inner_margin(12).show(ui, |ui| {
            ui.label(text);
            if self.recovery.len() > 1 {
                ui.label(RichText::new(format!("ほかに{}件あります。新しいものから順に表示します。", self.recovery.len() - 1)).small().color(p.sub));
            }
            ui.horizontal(|ui| {
                if ui.button("復元する").clicked() {
                    let Some(m) = self.recovery.pop() else { return };
                    self.reset_meeting();
                    self.meeting = m;
                    self.meeting.ended_at.get_or_insert_with(|| {
                        self.meeting.started_at + chrono::Duration::milliseconds(self.meeting.utterances.iter().map(|u| u.end_ms).max().unwrap_or(0) as i64)
                    });
                    self.unsaved = true;
                    self.show_all = true;
                    self.phase = Phase::Ended;
                }
                if ui.button("削除する").clicked()
                    && let Some(m) = self.recovery.pop()
                    && let Err(e) = self.store.clear_recovery(&m)
                {
                    self.notice = Some((format!("自動保存データを消せませんでした: {e}"), true));
                }
            });
        });
        ui.add_space(8.0);
    }

    fn device_ui(&mut self, ui: &mut Ui, p: &Palette) {
        section(ui, p, "会議の種類");
        ui.radio_value(&mut self.settings.mode, Mode::Online, "オンライン会議(Zoom・Teams など)");
        ui.radio_value(&mut self.settings.mode, Mode::InPerson, "対面(1本のマイクで全員の声を録る)");
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("音の入り口").strong().color(p.accent));
            if ui.small_button("一覧を更新").clicked() {
                self.refresh_devices();
            }
        });
        egui::Grid::new("devices").num_columns(2).spacing(vec2(16.0, 8.0)).show(ui, |ui| {
            ui.label("マイク");
            device_combo(ui, "mic", &mut self.settings.mic, &self.mics);
            ui.end_row();
            if self.settings.mode == Mode::Online {
                ui.label("PCの音・イヤホン");
                device_combo(ui, "pc", &mut self.settings.pc, &self.outs);
                ui.end_row();
            }
            ui.label("参加者の数");
            let s = &mut self.settings.max_speakers;
            let r = egui::ComboBox::from_id_salt("max")
                .selected_text(if *s == 0 { "自動".into() } else { format!("最大{s}人") })
                .show_ui(ui, |ui| {
                    ui.selectable_value(s, 0, "自動");
                    for n in 2..=10 {
                        ui.selectable_value(s, n, format!("最大{n}人"));
                    }
                });
            named(r.response, "参加者の数");
            ui.end_row();
        });
        let lost = |s: &Option<String>, l: &[DeviceInfo]| s.is_some() && connected(s, l).is_none();
        if lost(&self.settings.mic, &self.mics) || (self.settings.mode == Mode::Online && lost(&self.settings.pc, &self.outs)) {
            ui.label(RichText::new("前回選んだデバイスが接続されていません。このまま始めると、Windowsの既定のデバイスを使います。").color(p.warn));
        }
        if self.mics.is_empty() {
            ui.label(RichText::new("使えるマイクが見つかりません。接続してから「一覧を更新」を押してください。").color(p.warn));
        }
        if self.settings.mode == Mode::Online && self.outs.is_empty() {
            ui.label(RichText::new("音の出力先が見つかりません。イヤホンかスピーカーを接続するまで、相手の声は文字になりません。").color(p.warn));
        }
        if self.settings.mode == Mode::Online {
            ui.label(RichText::new("会議アプリで使うスピーカーやイヤホンを選びます。マイクは「自分」、PCの音は「参加者A、B…」として記録します。").small().color(p.sub));
            ui.checkbox(&mut self.settings.split_mic, "マイク側にも複数人いる(会議室から参加するとき)");
        }
    }

    fn claude_ui(&mut self, ui: &mut Ui, p: &Palette) {
        section(ui, p, "Claudeによる整理");
        let mut on = self.settings.claude;
        if ui.checkbox(&mut on, "議題・決定事項・不明点・ネクストアクションをClaudeで整理する").changed() {
            if on {
                self.dialog = Some(Dialog::Consent);
            } else {
                self.settings.claude = false;
            }
        }
        if !self.settings.claude {
            ui.label(RichText::new("オフの間は、どこにも通信しません。文字起こしと議事録の保存はそのまま使えます。").small().color(p.sub));
            return;
        }
        egui::Grid::new("claude").num_columns(2).spacing(vec2(16.0, 8.0)).show(ui, |ui| {
            ui.label("APIキー");
            ui.horizontal(|ui| {
                if self.has_key {
                    ui.label(RichText::new("登録済み").color(p.accent));
                    if ui.button("変更").clicked() {
                        self.dialog = Some(Dialog::Key(Default::default()));
                    }
                    if ui.button("削除").clicked() {
                        match secret::delete() {
                            Ok(()) => self.has_key = false,
                            Err(e) => self.notice = Some((format!("APIキーを削除できません: {e}"), true)),
                        }
                    }
                } else {
                    ui.label(RichText::new("未登録").color(p.warn));
                    if ui.button("登録する").clicked() {
                        self.dialog = Some(Dialog::Key(Default::default()));
                    }
                }
            });
            ui.end_row();
            ui.label("モデル");
            model_combo(ui, &mut self.settings.claude_model);
            ui.end_row();
            ui.label("更新の間隔");
            let s = &mut self.settings.interval_secs;
            let r = egui::ComboBox::from_id_salt("interval").selected_text(format!("{s}秒")).show_ui(ui, |ui| {
                for n in [30, 60, 120, 300] {
                    ui.selectable_value(s, n, format!("{n}秒"));
                }
            });
            named(r.response, "Claudeの更新の間隔");
            ui.end_row();
        });
    }

    // ---- 会議画面 ----

    fn header_ui(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        ui.horizontal(|ui| {
            match self.phase {
                Phase::Live => {
                    let paused = self.engine.as_ref().is_some_and(|e| e.ctl.paused.load(Relaxed));
                    let (t, c) = if paused { ("一時停止中", p.warn) } else { ("● 録音中", p.rec) };
                    ui.label(RichText::new(t).color(c).strong());
                    ui.label(clock(self.started.elapsed().as_millis() as u64));
                    if let Some(e) = &self.engine {
                        meter(ui, &p, "マイク", e.ctl.level(Source::Mic));
                        if self.settings.mode == Mode::Online {
                            meter(ui, &p, "PC", e.ctl.level(Source::Pc));
                        }
                    }
                }
                Phase::Ending => {
                    ui.spinner();
                    ui.label("残りの音声を文字にしています…");
                }
                _ => {
                    ui.label(RichText::new("会議終了").strong());
                    ui.label(RichText::new("内容を確認・修正してから保存できます").color(p.sub));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match self.phase {
                Phase::Live => {
                    if ui.add(egui::Button::new(RichText::new("会議を終了").color(on_accent(ui))).fill(p.accent)).clicked() {
                        self.end();
                    }
                    if let Some(e) = &self.engine {
                        let paused = e.ctl.paused.load(Relaxed);
                        if ui.button(if paused { "再開" } else { "一時停止" }).clicked() {
                            e.ctl.paused.store(!paused, Relaxed);
                        }
                    }
                    if ui.toggle_value(&mut self.settings.always_on_top, "最前面").changed() {
                        self.apply_level(ui.ctx());
                    }
                    self.theme_ui(ui);
                }
                Phase::Ended => {
                    if ui.add(egui::Button::new(RichText::new("議事録を保存").color(on_accent(ui))).fill(p.accent)).clicked() {
                        self.save_minutes();
                    }
                    if ui.button("新しい会議").clicked() {
                        if self.unsaved {
                            self.dialog = Some(Dialog::Discard { quit: false });
                        } else {
                            self.discard();
                        }
                    }
                    self.theme_ui(ui);
                }
                _ => {}
            });
        });
        for s in self.device_status.iter().flatten() {
            ui.label(RichText::new(s).color(p.warn));
        }
        if let Some(path) = self.saved_path.clone() {
            ui.horizontal(|ui| {
                ui.label(RichText::new("保存しました").color(p.accent));
                if ui.button("議事録を開く").clicked() {
                    self.open(&path);
                }
                if ui.button("フォルダを開く").clicked()
                    && let Some(d) = path.parent()
                {
                    self.open(d);
                }
            });
        }
        egui::Frame::new().fill(p.soft).corner_radius(8).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("次にすること").small().color(p.accent).strong());
            let a = &self.meeting.analysis;
            let text = if !a.next_action.is_empty() {
                RichText::new(&a.next_action).size(19.0).strong()
            } else if self.claude_on() {
                RichText::new("会話が進むと、ここに表示します").color(p.sub)
            } else {
                RichText::new("Claudeによる整理がオフです。右の欄の「Claudeを使う」で始められます").color(p.sub)
            };
            ui.add(egui::Label::new(text).wrap());
        });
    }

    fn transcript_ui(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let live = self.phase != Phase::Ended;
        egui::ScrollArea::vertical().id_salt("log").auto_shrink(false).stick_to_bottom(live).show(ui, |ui| {
            let n = self.meeting.utterances.len();
            let from = if self.show_all { 0 } else { n.saturating_sub(VISIBLE) };
            if from > 0 && ui.button(format!("以前の発言{from}件を表示")).clicked() {
                self.show_all = true;
            }
            if n == 0 && self.partial.iter().all(|x| x.1.is_empty()) {
                ui.label(RichText::new("話し始めると、ここに文字が出ます。").color(p.sub));
            }
            let mut open = None;
            let mut edited = false;
            let mut prev = None;
            for i in from..n {
                let (id, speaker, start) = (self.meeting.utterances[i].id, self.meeting.utterances[i].speaker, self.meeting.utterances[i].start_ms);
                let first = prev != Some(speaker);
                prev = Some(speaker);
                let w = ui.available_width();
                if let Some((_, h)) = self.heights.get(&id).filter(|x| x.0 == w)
                    && !ui.is_rect_visible(egui::Rect::from_min_size(ui.cursor().min, vec2(w, *h)))
                {
                    ui.allocate_space(vec2(w, *h));
                    continue;
                }
                let r = ui.push_id(id, |ui| {
                    if first {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let name = self.meeting.speaker_label(speaker);
                            let l = egui::Label::new(RichText::new(name).strong().color(speaker_color(ui, speaker))).sense(egui::Sense::click());
                            if ui.add(l).on_hover_text("名前を変更").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                open = Some(speaker);
                            }
                            ui.label(RichText::new(clock(start)).small().color(p.sub));
                        });
                    }
                    let u = &mut self.meeting.utterances[i];
                    if live {
                        ui.add(egui::Label::new(RichText::new(&u.text).line_height(Some(23.0))).wrap());
                    } else {
                        edited |= plain_edit(ui, &mut u.text).changed();
                    }
                });
                self.heights.insert(id, (w, r.response.rect.height()));
            }
            for (i, (start, t)) in self.partial.iter().enumerate().filter(|x| !x.1.1.is_empty()) {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(if i == Source::Mic as usize { "マイク" } else { "PCの音" }).small().color(p.sub));
                    ui.label(RichText::new(clock(*start)).small().color(p.sub));
                });
                ui.add(egui::Label::new(RichText::new(t).color(p.sub).line_height(Some(23.0))).wrap());
            }
            if edited {
                self.touch();
            }
            if let Some(id) = open {
                let name = self.meeting.names.get(&id).map(|n| n.name.clone()).unwrap_or_default();
                self.dialog = Some(Dialog::Speaker { id, name });
            }
            ui.add_space(12.0);
        });
    }

    fn board_ui(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        // 長い文でもボタンを押し出さないよう、ボタンとは別の行に出す。
        if let Some((e, retry)) = self.claude_error.as_ref().filter(|_| !self.inflight) {
            let t = if *retry { format!("{e}(自動で再試行します)") } else { e.clone() };
            ui.add(egui::Label::new(RichText::new(t).color(p.warn)).wrap());
        }
        ui.horizontal(|ui| {
            if self.inflight {
                ui.spinner();
                ui.label(RichText::new(if self.phase == Phase::Ended { "議事録を仕上げています…" } else { "整理しています…" }).color(p.sub));
            }
            // 会議中にキーやモデルの誤りが分かっても、会議をやめずに直せるようにする。
            if !self.claude_on() {
                if ui.button("Claudeを使う").clicked() {
                    self.dialog = Some(if self.settings.claude { Dialog::Key(Default::default()) } else { Dialog::Consent });
                }
            } else if self.claude_error.as_ref().is_some_and(|e| !e.1) && ui.button("設定を直す").clicked() {
                self.dialog = Some(Dialog::Key(Default::default()));
            }
            if self.claude_on() && !self.inflight && !self.meeting.utterances.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let t = if self.phase == Phase::Ended { "仕上げ直す" } else { "今すぐ更新" };
                    if ui.button(t).clicked() {
                        self.request(self.phase == Phase::Ended);
                    }
                });
            }
        });
        egui::ScrollArea::vertical().id_salt("board").auto_shrink(false).show(ui, |ui| {
            let m = &mut self.meeting;
            let (a, locked, removed) = (&mut m.analysis, &mut m.locked, &mut m.removed);
            let mut changed = false;
            if self.phase == Phase::Ended {
                section(ui, &p, "会議名");
                if named(ui.add(TextEdit::singleline(&mut a.title).hint_text("会議名").desired_width(f32::INFINITY)), "会議名の編集").changed() {
                    locked.insert("title".into());
                    changed = true;
                }
                section(ui, &p, "要約");
                if named(ui.add(TextEdit::multiline(&mut a.summary).desired_rows(3).desired_width(f32::INFINITY)), "要約の編集").changed() {
                    locked.insert("summary".into());
                    changed = true;
                }
            } else {
                section(ui, &p, "今の流れ");
                let t = if a.flow.is_empty() { RichText::new("まだありません").color(p.sub) } else { RichText::new(&a.flow) };
                ui.add(egui::Label::new(t).wrap());
            }

            let mut gone: Vec<(String, String)> = vec![];
            if head(ui, &p, "ネクストアクション", a.actions.iter().filter(|x| !x.done).count()) {
                a.actions.push(Action { id: new_id("a"), ..Default::default() });
                locked.insert(a.actions.last().unwrap().id.clone());
                changed = true;
            }
            for x in &mut a.actions {
                // 入力中に整理結果が更新されて行が動いても、カーソルが別の項目へ移らないよう、項目ごとにIDを固定する。
                let key = ("action", x.id.clone());
                let c = ui.push_id(&key, |ui| row(ui, Some(&mut x.done), &mut x.task, || gone.push((x.id.clone(), String::new())))).inner;
                let c2 = ui.push_id((&key, "detail"), |ui| ui
                    .horizontal(|ui| {
                        ui.add_space(30.0);
                        ui.label(RichText::new("担当").small().color(p.sub));
                        let w = (ui.available_width() - 60.0) / 2.0;
                        let c = named(ui.add(TextEdit::singleline(&mut x.assignee).hint_text("未定").desired_width(w)), "担当者").changed();
                        ui.label(RichText::new("期限").small().color(p.sub));
                        c | named(ui.add(TextEdit::singleline(&mut x.due).hint_text("未定").desired_width(w - 20.0)), "期限の編集").changed()
                    })
                    .inner).inner;
                if c || c2 {
                    locked.insert(x.id.clone());
                    changed = true;
                }
            }
            if head(ui, &p, "決定事項", a.decisions.len()) {
                a.decisions.push(Decision { id: new_id("d"), ..Default::default() });
                locked.insert(a.decisions.last().unwrap().id.clone());
                changed = true;
            }
            for x in &mut a.decisions {
                if ui.push_id(("decision", x.id.clone()), |ui| row(ui, None, &mut x.text, || gone.push((x.id.clone(), String::new())))).inner {
                    locked.insert(x.id.clone());
                    changed = true;
                }
            }
            if head(ui, &p, "不明点・確認事項", a.questions.iter().filter(|x| !x.resolved).count()) {
                a.questions.push(Question { id: new_id("q"), ..Default::default() });
                locked.insert(a.questions.last().unwrap().id.clone());
                changed = true;
            }
            for x in &mut a.questions {
                if ui.push_id(("question", x.id.clone()), |ui| row(ui, Some(&mut x.resolved), &mut x.text, || gone.push((x.id.clone(), String::new())))).inner {
                    locked.insert(x.id.clone());
                    changed = true;
                }
            }
            section(ui, &p, "議題");
            if a.topics.is_empty() {
                ui.label(RichText::new("まだありません").color(p.sub));
            }
            for x in &a.topics {
                let (mark, c) = match x.status {
                    TopicStatus::NotStarted => ("これから", p.sub),
                    TopicStatus::InProgress => ("進行中", p.accent),
                    TopicStatus::Done => ("完了", p.sub),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&x.title).strong());
                    ui.label(RichText::new(mark).small().color(c));
                });
                ui.add(egui::Label::new(RichText::new(&x.summary).color(p.sub)).wrap());
            }
            for (id, text) in &mut gone {
                let find = a.actions.iter().map(|x| (&x.id, &x.task)).chain(a.decisions.iter().map(|x| (&x.id, &x.text))).chain(a.questions.iter().map(|x| (&x.id, &x.text)));
                *text = find.filter(|x| x.0 == id).map(|x| x.1.clone()).next().unwrap_or_default();
            }
            for (id, text) in gone {
                a.actions.retain(|x| x.id != id);
                a.decisions.retain(|x| x.id != id);
                a.questions.retain(|x| x.id != id);
                locked.remove(&id);
                removed.insert(id, text);
                changed = true;
            }
            if changed {
                self.touch();
            }
            ui.add_space(16.0);
        });
    }

    // ---- ダイアログ ----

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.dialog.take() else { return };
        // 名前の入力中に、その話者がほかの人にまとめられることがある。
        if let Dialog::Speaker { id, .. } = &mut d {
            *id = self.resolve(*id);
        }
        let mut keep = true;
        let r = egui::Modal::new(egui::Id::unique("dialog")).frame(egui::Frame::popup(&ctx.global_style()).inner_margin(20)).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            let p = palette(ui);
            match &mut d {
                Dialog::Speaker { id, name } => {
                    ui.heading(format!("{}の名前", self.meeting.speaker_label(*id)));
                    let e = named(ui.add(TextEdit::singleline(name).hint_text("名前").char_limit(40).desired_width(f32::INFINITY)), "話者の名前");
                    let enter = e.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let others: Vec<_> = self.meeting.speakers().into_iter().filter(|s| s != id && *id != 0).collect();
                    if !others.is_empty() {
                        ui.label(RichText::new("同じ人が分かれているときは、まとめる相手を選びます").small().color(p.sub));
                        ui.horizontal_wrapped(|ui| {
                            for o in others {
                                if ui.button(self.meeting.speaker_label(o)).clicked() {
                                    self.merge(*id, o);
                                    if let Some(e) = &self.engine {
                                        let _ = e.commands.send(Command::Merge(*id, o));
                                    }
                                    keep = false;
                                }
                            }
                        });
                    }
                    buttons(ui, |ui| {
                        if primary(ui, &p, "決定") || enter {
                            let n = name.trim().to_string();
                            // 空欄で決定したときは「参加者A」などに戻し、Claudeの推定でも上書きしない。
                            self.meeting.names.insert(*id, crate::model::SpeakerName { name: n, manual: true });
                            self.touch();
                            keep = false;
                        }
                        keep &= !ui.button("やめる").clicked();
                    });
                }
                Dialog::Consent => {
                    ui.heading("会議の内容をClaudeに送ります");
                    ui.label("送るもの: 文字起こしのテキスト、話者名、整理した内容");
                    ui.label("送らないもの: 音声、声の特徴");
                    ui.label("送り先はAnthropic社のClaude API(インターネット上のサービス)です。データはAnthropic社の規約に従って一定期間保持されます。勤務先の規程と、参加者の了解を確認してください。");
                    buttons(ui, |ui| {
                        if primary(ui, &p, "確認して有効にする") {
                            self.settings.claude = true;
                            keep = false;
                            if !self.has_key && self.phase != Phase::Setup {
                                self.dialog = Some(Dialog::Key(Default::default()));
                            }
                        }
                        keep &= !ui.button("やめる").clicked();
                    });
                }
                Dialog::Key(k) => {
                    ui.heading("Claude APIキー");
                    ui.label(RichText::new("Claude Consoleで発行したキーを貼り付けます。Windowsの資格情報マネージャーに保存し、ファイルには書きません。").color(p.sub));
                    named(ui.add(TextEdit::singleline(&mut **k).password(true).hint_text("sk-ant-…").desired_width(f32::INFINITY)), "APIキーの入力");
                    if self.has_key {
                        ui.label(RichText::new("登録済みです。キーを変えないときは空欄のまま保存します。").small().color(p.sub));
                    }
                    if self.phase != Phase::Setup {
                        ui.horizontal(|ui| {
                            ui.label("モデル");
                            model_combo(ui, &mut self.settings.claude_model);
                        });
                    }
                    buttons(ui, |ui| {
                        if primary(ui, &p, "保存") {
                            let r = if self.has_key && k.trim().is_empty() { Ok(()) } else { secret::save(k) };
                            match r {
                                Ok(()) => {
                                    self.has_key = true;
                                    self.claude_error = None;
                                    self.notice = None;
                                    keep = false;
                                }
                                Err(e) => self.notice = Some((e.to_string(), true)),
                            }
                        }
                        keep &= !ui.button("やめる").clicked();
                    });
                    if let Some((n, _)) = &self.notice {
                        ui.label(RichText::new(n).color(p.warn));
                    }
                }
                Dialog::Discard { quit } => {
                    ui.heading("議事録を保存していません");
                    ui.label("保存せずに進むと、この会議の内容は消えます。");
                    buttons(ui, |ui| {
                        if primary(ui, &p, "保存する") && self.save_minutes() {
                            keep = false;
                            if *quit { self.quitting = true } else { self.discard() }
                        }
                        if ui.button("保存せずに消す").clicked() {
                            keep = false;
                            self.discard();
                            self.quitting = *quit;
                        }
                        keep &= !ui.button("やめる").clicked();
                    });
                }
                Dialog::Quit => {
                    ui.heading("録音中です");
                    ui.label("先に会議を終了すると、議事録を保存できます。");
                    buttons(ui, |ui| {
                        if primary(ui, &p, "会議を終了する") {
                            self.end();
                            keep = false;
                        }
                        keep &= !ui.button("録音を続ける").clicked();
                    });
                }
            }
        });
        if keep && !r.should_close() && self.dialog.is_none() {
            self.dialog = Some(d);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.apply_theme(ctx);
        self.poll(ctx);
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            let d = match self.phase {
                Phase::Live | Phase::Ending => Some(Dialog::Quit),
                Phase::Ended if self.unsaved => Some(Dialog::Discard { quit: true }),
                _ => None,
            };
            if d.is_some() {
                self.dialog = d;
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                // 最小化したまま閉じようとしたときも、確認が見えるようにする。
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        if self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let p = palette(ui);
        if let Some((n, _)) = self.notice.clone() {
            egui::Panel::bottom("notice").show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("閉じる").clicked() {
                        self.notice = None;
                    }
                    ui.add(egui::Label::new(RichText::new(n).color(p.warn)).wrap());
                });
            });
        }
        if self.phase == Phase::Setup {
            egui::Panel::bottom("start").show(ui, |ui| self.start_ui(ui));
            egui::CentralPanel::default().show(ui, |ui| self.setup_ui(ui));
        } else {
            egui::Panel::top("head").show(ui, |ui| {
                ui.add_space(6.0);
                self.header_ui(ui);
                ui.add_space(6.0);
            });
            let w = ui.available_width();
            egui::Panel::right("board").resizable(true).default_size(w * 0.45).size_range(280.0..=(w * 0.7).max(281.0)).show(ui, |ui| {
                ui.add_space(6.0);
                self.board_ui(ui);
            });
            egui::CentralPanel::default().show(ui, |ui| self.transcript_ui(ui));
        }
        let ctx = ui.ctx().clone();
        self.dialogs(&ctx);
    }
}

// ---- 部品 ----

/// 画面読み上げソフト向けに、見た目の見出しがない部品へ名前を付ける。
fn named(r: egui::Response, name: &str) -> egui::Response {
    r.ctx.accesskit_node_builder(r.id, |n| n.set_label(name));
    r
}

/// 認識に使うCPUスレッド数。会議アプリの動作を妨げないよう、物理コアの半分を目安にする。
fn threads() -> i32 {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(2, 6)) as i32
}

fn on_accent(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_rgb(16, 24, 24) } else { Color32::WHITE }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-user-{}", chrono::Local::now().timestamp_millis())
}

fn section(ui: &mut Ui, p: &Palette, t: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(t).strong().color(p.accent));
}

/// 件数と追加ボタンの付いた見出し。追加が押されたら true。
fn head(ui: &mut Ui, p: &Palette, t: &str, n: usize) -> bool {
    ui.add_space(10.0);
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(RichText::new(t).strong().color(p.accent));
        ui.label(RichText::new(n.to_string()).color(p.sub));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.small_button("追加").clicked()).inner
    })
    .inner
}

/// 枠のない編集欄。文章として読め、そのまま直せる。
fn plain_edit(ui: &mut Ui, t: &mut String) -> egui::Response {
    named(ui.add(TextEdit::multiline(t).frame(egui::Frame::NONE).desired_rows(1).desired_width(f32::INFINITY)), "発言")
}

fn row(ui: &mut Ui, check: Option<&mut bool>, text: &mut String, remove: impl FnOnce()) -> bool {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().interact_size.y = 20.0;
        let mut c = match check {
            Some(b) => named(ui.checkbox(b, ""), "済み").changed(),
            None => {
                ui.label("・");
                false
            }
        };
        let w = ui.available_width() - 44.0;
        c |= named(ui.add(TextEdit::multiline(text).frame(egui::Frame::NONE).desired_rows(1).desired_width(w)), "項目の内容").changed();
        if ui.small_button("×").on_hover_text("削除").clicked() {
            remove();
        }
        c
    })
    .inner
}

fn meter(ui: &mut Ui, p: &Palette, name: &str, level: f32) {
    ui.label(RichText::new(name).small().color(p.sub));
    let (r, _) = ui.allocate_exact_size(vec2(64.0, 6.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 3, p.line);
    // 小さな声でも振れが見えるよう、-60〜0dBを0〜1に直す。
    let v = ((20.0 * level.max(1e-6).log10() + 60.0) / 60.0).clamp(0.0, 1.0);
    let mut f = r;
    f.set_width(r.width() * v);
    ui.painter().rect_filled(f, 3, p.accent);
}

fn speaker_color(ui: &Ui, id: SpeakerId) -> Color32 {
    const LIGHT: [(u8, u8, u8); 6] = [(29, 35, 41), (20, 90, 160), (160, 60, 20), (110, 50, 150), (20, 110, 50), (150, 30, 90)];
    const DARK: [(u8, u8, u8); 6] = [(230, 233, 236), (125, 185, 245), (245, 165, 120), (200, 160, 240), (130, 210, 150), (245, 150, 195)];
    let t = if ui.visuals().dark_mode { DARK } else { LIGHT };
    let (r, g, b) = if id == 0 { t[0] } else { t[1 + (id as usize - 1) % 5] };
    Color32::from_rgb(r, g, b)
}

fn device_combo(ui: &mut Ui, id: &str, sel: &mut Option<String>, list: &[DeviceInfo]) {
    let name = sel.as_ref().and_then(|s| list.iter().find(|d| d.id == *s)).map_or("Windowsの既定のデバイス", |d| &d.name);
    let r = egui::ComboBox::from_id_salt(id).selected_text(name).width(400.0).truncate().show_ui(ui, |ui| {
        ui.selectable_value(sel, None, "Windowsの既定のデバイス");
        for d in list {
            ui.selectable_value(sel, Some(d.id.clone()), &d.name);
        }
    });
    named(r.response, if id == "mic" { "マイクのデバイス" } else { "PCの音のデバイス" });
}

fn buttons(ui: &mut Ui, f: impl FnOnce(&mut Ui)) {
    ui.add_space(10.0);
    ui.horizontal(f);
}

fn primary(ui: &mut Ui, p: &Palette, t: &str) -> bool {
    ui.add(egui::Button::new(RichText::new(t).color(on_accent(ui))).fill(p.accent).stroke(Stroke::NONE)).clicked()
}

fn model_combo(ui: &mut Ui, m: &mut String) {
    let name = MODELS.iter().find(|x| x.0 == *m).map_or("", |x| x.1);
    let r = egui::ComboBox::from_id_salt("model").selected_text(name).width(220.0).show_ui(ui, |ui| {
        for (id, label) in MODELS {
            ui.selectable_value(m, id.to_string(), label);
        }
    });
    named(r.response, "Claudeのモデル");
}

/// 選んだデバイスが今つながっていればそのID。なければ None(既定のデバイス)。
fn connected(sel: &Option<String>, list: &[DeviceInfo]) -> Option<String> {
    sel.clone().filter(|s| list.iter().any(|d| d.id == *s))
}

/// 既定のアプリで開く。explorer.exe に渡す方法は、名前にカンマがあると開けない。
fn shell_open(p: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let w: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    let null = std::ptr::null();
    // SAFETY: w は0で終わり、呼び出しが終わるまで有効。ほかの引数は省略を表すnull。
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), null, w.as_ptr(), null, null, SW_SHOWNORMAL) };
    r as usize > 32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Analysis, SpeakerName, Utterance};
    use crossbeam_channel::Sender;
    use egui_kittest::{Harness, kittest::Queryable};

    /// 録音中の状態にしたアプリ。
    fn live(name: &str) -> (App, Sender<Event>, PathBuf) {
        let d = std::env::temp_dir().join(format!("re-otomoji-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut a = App::new(&egui::Context::default(), Store::at(d.clone()).unwrap()).unwrap();
        let (e, tx) = Engine::fake();
        a.reset_meeting();
        a.engine = Some(e);
        a.phase = Phase::Live;
        (a, tx, d)
    }
    fn say(id: u64, speaker: SpeakerId) -> Event {
        Event::Final(Utterance { id, source: Source::Pc, speaker, start_ms: id * 1000, end_ms: id * 1000 + 900, text: format!("発言{id}") })
    }
    fn action(id: &str) -> Action {
        Action { id: id.into(), task: id.into(), ..Default::default() }
    }

    #[test]
    fn late_speech_follows_a_merge() {
        let (mut a, tx, d) = live("merge");
        let ctx = egui::Context::default();
        tx.send(say(1, 1)).unwrap();
        tx.send(say(2, 2)).unwrap();
        a.poll(&ctx);
        a.meeting.names.insert(2, SpeakerName { name: "佐藤".into(), manual: true });
        a.merge(2, 1);
        // まとめる前に認識が始まっていた発言
        tx.send(say(3, 2)).unwrap();
        a.poll(&ctx);
        assert_eq!(a.meeting.speakers(), [1]);
        assert_eq!(a.meeting.speaker_label(1), "佐藤");
        // 互いにまとめ合っても止まらない
        a.merge(1, 2);
        assert_eq!(a.resolve(2), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn finishing_clears_live_state() {
        let (mut a, tx, d) = live("finish");
        let ctx = egui::Context::default();
        a.dialog = Some(Dialog::Quit);
        tx.send(say(1, 1)).unwrap();
        tx.send(Event::Status(Source::Pc, Some("再接続を待っています".into()))).unwrap();
        tx.send(Event::Partial { source: Source::Pc, start_ms: 0, text: "途中".into() }).unwrap();
        a.poll(&ctx);
        assert!(a.device_status[1].is_some());
        a.end();
        assert!(a.phase == Phase::Ending);
        tx.send(Event::Finished).unwrap();
        a.poll(&ctx);
        assert!(a.phase == Phase::Ended && a.engine.is_none() && a.dialog.is_none());
        assert!(a.device_status.iter().all(|s| s.is_none()) && a.partial.iter().all(|p| p.1.is_empty()));
        assert!(a.meeting.ended_at.is_some() && a.unsaved);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn meeting_can_be_saved_when_recognition_dies() {
        let (mut a, tx, d) = live("dead");
        let ctx = egui::Context::default();
        tx.send(say(1, 1)).unwrap();
        a.poll(&ctx);
        assert!(a.phase == Phase::Live);
        // Finished を送らずに認識スレッドが終わる
        a.engine.as_ref().unwrap().stop();
        std::thread::sleep(Duration::from_millis(100));
        a.poll(&ctx);
        assert!(a.phase == Phase::Ended && a.notice.is_some());
        assert_eq!(a.meeting.utterances.len(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn typing_stays_on_the_same_item_when_the_board_updates() {
        let (mut a, _tx, d) = live("focus");
        a.meeting.analysis.actions = vec![action("a1"), action("a2")];
        let mut h = Harness::builder().allow_missing_glyphs().build_ui_state(|ui, a: &mut App| a.board_ui(ui), a);
        h.run_steps(2);
        h.get_all_by_label("担当者").nth(1).unwrap().focus();
        h.run_steps(2);
        // 入力中に、上へ項目が増え、並びも変わる
        h.state_mut().meeting.apply_analysis(Analysis { actions: vec![action("a9"), action("a2"), action("a1")], ..Default::default() });
        h.run_steps(2);
        h.get_all_by_label("担当者").nth(1).unwrap().type_text("佐藤");
        h.run_steps(2);
        let got: Vec<_> = h.state().meeting.analysis.actions.iter().map(|x| (x.id.as_str(), x.assignee.as_str())).collect();
        assert_eq!(got, [("a9", ""), ("a2", "佐藤"), ("a1", "")]);
        assert!(h.state().meeting.locked.contains("a2"));
        drop(h);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn key_error_can_be_fixed_during_the_meeting() {
        let (mut a, tx, d) = live("key");
        tx.send(say(1, 1)).unwrap();
        a.poll(&egui::Context::default());
        (a.settings.claude, a.has_key) = (true, true);
        a.claude_error = Some(("長い説明".repeat(40), false));
        let mut h = Harness::builder().with_size(vec2(320.0, 500.0)).allow_missing_glyphs().build_ui_state(|ui, a: &mut App| a.board_ui(ui), a);
        h.run_steps(2);
        for b in ["設定を直す", "今すぐ更新"] {
            let r = h.get_by_label(b).rect();
            assert!(r.left() >= 0.0 && r.right() <= 320.0 && r.bottom() <= 500.0, "{b} {r:?}");
        }
        h.get_by_label("設定を直す").click();
        h.run_steps(2);
        assert!(matches!(h.state().dialog, Some(Dialog::Key(_))));
        drop(h);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unplugged_device_falls_back_but_stays_selected() {
        let list = [DeviceInfo { id: "x".into(), name: "X".into() }];
        assert_eq!(connected(&Some("x".into()), &list), Some("x".into()));
        assert_eq!(connected(&Some("gone".into()), &list), None);
        assert_eq!(connected(&None, &list), None);
    }
}
