//! 画面を実際に描画して操作する。`UI_SHOTS=フォルダ` を付けると画像も書き出す。
use eframe::egui::Vec2;
use egui_kittest::{Harness, kittest::Queryable};
use re_otomoji::{app::App, model::*, store::Store};

/// GPUドライバによっては同時描画で異常終了するため、画面のテストは1件ずつ行う。
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store(name: &str) -> (Store, std::path::PathBuf) {
    let d = std::env::temp_dir().join(format!("re-otomoji-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    (Store::at(d.clone()).unwrap(), d)
}
fn harness(s: Store) -> Harness<'static, App> {
    Harness::builder().with_size(Vec2::new(1120.0, 760.0)).build_eframe(move |cc| App::new(&cc.egui_ctx, s).unwrap())
}
fn shot(h: &mut Harness<'_, App>, name: &str) {
    if let Some(d) = std::env::var_os("UI_SHOTS") {
        h.render().unwrap().save(std::path::Path::new(&d).join(format!("{name}.png"))).unwrap();
    }
}
fn sample() -> Meeting {
    let mut m = Meeting::new();
    for (i, (s, t)) in [
        (0, "それでは、来月の展示会について打ち合わせを始めます。"),
        (1, "田中です。ブースの広さは、予算の都合で6メートル四方に決めました。"),
        (0, "ありがとうございます。パンフレットの印刷は、佐藤さんにお願いできますか。"),
        (2, "はい、来週の水曜日までに入稿します。"),
        (1, "配布する部数はまだ決まっていません。去年の実績を確認する必要がありますね。"),
    ]
    .into_iter()
    .enumerate()
    {
        let (id, t0) = (i as u64 + 1, i as u64 * 7000);
        m.insert(Utterance { id, source: if s == 0 { Source::Mic } else { Source::Pc }, speaker: s, start_ms: t0, end_ms: t0 + 6000, text: t.into() });
    }
    m.apply_analysis(Analysis {
        title: "展示会の準備打ち合わせ".into(),
        next_action: "パンフレットの部数を決めるため、去年の実績を誰が確認するか決める".into(),
        flow: "ブースの広さが決まり、印刷の担当と部数の話に移っています。".into(),
        summary: "来月の展示会に向けて、ブースの広さと印刷の担当を決めました。部数は去年の実績を見て決めます。".into(),
        topics: vec![
            Topic { id: "t1".into(), title: "ブースの広さ".into(), status: TopicStatus::Done, summary: "6メートル四方に決定".into() },
            Topic { id: "t2".into(), title: "パンフレット".into(), status: TopicStatus::InProgress, summary: "担当は決定、部数は未定".into() },
        ],
        decisions: vec![Decision { id: "d1".into(), text: "ブースは6メートル四方にする".into(), evidence: vec![2] }],
        questions: vec![Question { id: "q1".into(), text: "パンフレットは何部配布するか".into(), resolved: false, evidence: vec![5] }],
        actions: vec![
            Action { id: "a1".into(), task: "パンフレットを入稿する".into(), assignee: "佐藤".into(), due: "来週の水曜日".into(), done: false, evidence: vec![4] },
            Action { id: "a2".into(), task: "去年の配布実績を確認する".into(), evidence: vec![5], ..Default::default() },
        ],
        speaker_names: vec![GuessedName { speaker: 1, name: "田中".into() }, GuessedName { speaker: 2, name: "佐藤".into() }],
    });
    m
}

#[test]
fn setup_asks_before_sending_to_claude() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (s, d) = store("setup");
    let mut h = harness(s);
    h.run_steps(3);
    shot(&mut h, "setup");
    assert!(!h.ctx.global_style().visuals.dark_mode, "既定はホワイト");
    h.get_by_label("ダークにする").click();
    h.run_steps(3);
    assert!(h.ctx.global_style().visuals.dark_mode);
    shot(&mut h, "setup_dark");
    let saved = std::fs::read_to_string(d.join("settings.json")).unwrap();
    assert!(saved.contains("\"theme\": \"Dark\""), "次に開いたときも同じ色にする");
    h.get_by_label("ホワイトにする").click();
    h.run_steps(3);
    assert!(!h.ctx.global_style().visuals.dark_mode);
    h.get_by_label_contains("Claudeで整理する").click();
    h.run_steps(3);
    shot(&mut h, "consent");
    h.get_by_label_contains("送らないもの");
    h.get_by_label("やめる").click();
    h.run_steps(3);
    assert!(h.query_by_label("モデル").is_none(), "同意しなければ有効にならない");
    h.get_by_label_contains("Claudeで整理する").click();
    h.run_steps(3);
    h.get_by_label("確認して有効にする").click();
    h.run_steps(3);
    h.get_by_label("モデル");
    shot(&mut h, "setup_claude");
    drop(h);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn recovered_meeting_can_be_edited_and_saved() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (s, d) = store("rec");
    let out = d.join("out");
    s.save_recovery(&sample()).unwrap();
    s.save_settings(&re_otomoji::store::Settings { output_dir: out.clone(), ..Default::default() }).unwrap();
    let mut h = harness(s);
    h.run_steps(3);
    h.get_by_label("復元する").click();
    h.run_steps(4);
    shot(&mut h, "ended");
    assert_eq!(h.get_all_by_label("田中(推定)").count(), 2);
    h.get_all_by_label("佐藤(推定)").next().unwrap().click();
    h.run_steps(3);
    shot(&mut h, "rename");
    h.get_by_label("話者の名前").focus();
    h.run_steps(2);
    h.get_by_label("話者の名前").type_text("花子");
    h.run_steps(2);
    h.get_by_label("決定").click();
    h.run_steps(3);
    h.get_by_label("議事録を保存").click();
    h.run_steps(3);
    h.get_by_label("保存しました");
    let f = std::fs::read_dir(&out).unwrap().next().unwrap().unwrap().path();
    let html = std::fs::read_to_string(&f).unwrap();
    assert!(html.contains("花子") && html.contains("ブースは6メートル四方にする"));
    let left = std::fs::read_dir(&d).unwrap().flatten().any(|f| f.path().extension().is_some_and(|e| e == "recovery"));
    assert!(!left, "保存後は自動保存データを残さない");
    if let Some(s) = std::env::var_os("UI_SHOTS") {
        std::fs::copy(&f, std::path::Path::new(&s).join("minutes.html")).unwrap();
    }
    drop(h);
    let _ = std::fs::remove_dir_all(d);
}
