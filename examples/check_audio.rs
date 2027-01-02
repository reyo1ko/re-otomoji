//! 実際のデバイスで録音できるかを確かめる。
//! 使い方: check_audio pc    PCの音を10秒取り込み、文字にする(何か再生しながら実行)
//!         check_audio mic   マイクを3秒開き、届いた音の量だけを表示する(内容は処理しない)
use re_otomoji::{audio, engine::Recognizers, model::Source, models::Models, segment::RATE};
use std::{sync::{Arc, atomic::Ordering::Relaxed}, time::{Duration, Instant}};

fn main() {
    let pc = std::env::args().nth(1).as_deref() == Some("pc");
    let (source, secs) = if pc { (Source::Pc, 10) } else { (Source::Mic, 3) };
    println!("デバイス数 {}", audio::devices(source).unwrap().len());
    let ctl = Arc::new(audio::Control::default());
    let c = ctl.clone();
    let t = std::thread::spawn(move || {
        let mut all = vec![];
        audio::capture(source, None, c, Instant::now(), |x| if let audio::Sound::Samples(x) = x { all.extend_from_slice(x) }, |s| println!("状態 {s:?}")).unwrap();
        all
    });
    std::thread::sleep(Duration::from_secs(secs));
    ctl.stop.store(true, Relaxed);
    let x = t.join().unwrap();
    println!("{:.2}秒分 / 実時間{secs}秒  最大音量 {:.3}", x.len() as f32 / RATE as f32, x.iter().fold(0.0f32, |m, v| m.max(v.abs())));
    if pc {
        println!("{}", Recognizers::load(&Models::locate().unwrap(), 4).unwrap().accurate(&x));
    }
}
