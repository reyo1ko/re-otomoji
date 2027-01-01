//! 録音の代わりにWAVを実時間で流し、仮の文と確定文がどれだけ遅れて出るかを測る。
//! 使い方: simulate <online|inperson> <PC側wav または -> <マイク側wav または ->
use re_otomoji::{
    engine::{Event, Options, Recognizers, run_samples},
    model::{Source, clock, default_label},
    models::Models,
};
use std::{sync::Mutex, time::Instant};

fn load(p: &str) -> Vec<f32> {
    let mut r = hound::WavReader::open(p).unwrap();
    assert_eq!((r.spec().sample_rate, r.spec().channels), (16000, 1), "16kHzモノラルのWAVが必要");
    match r.spec().sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().map(|x| x.unwrap()).collect(),
        hound::SampleFormat::Int => r.samples::<i16>().map(|x| x.unwrap() as f32 / 32768.0).collect(),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let m = Models::locate().unwrap();
    let t = Instant::now();
    m.verify().unwrap();
    println!("照合 {:.1}s", t.elapsed().as_secs_f32());
    let t = Instant::now();
    let rec = Recognizers::load(&m, 4).unwrap();
    println!("読み込み {:.1}s", t.elapsed().as_secs_f32());
    let mut inputs = vec![];
    for (s, p) in [(Source::Pc, &a[2]), (Source::Mic, &a[3])] {
        if p != "-" {
            inputs.push((s, load(p)));
        }
    }
    let has = |s| inputs.iter().any(|i: &(Source, Vec<f32>)| i.0 == s).then_some(None);
    let opt = Options { mic: has(Source::Mic), pc: has(Source::Pc), split_mic: a[1] == "inperson", max_speakers: 0, threads: 4 };
    let t0 = Instant::now();
    let (lat, first) = (Mutex::new(vec![]), Mutex::new((u64::MAX, vec![])));
    run_samples(&m, &rec, &opt, inputs, true, |e| {
        let now = t0.elapsed().as_millis() as u64;
        match e {
            Event::Partial { start_ms, text, .. } if !text.is_empty() => {
                let mut f = first.lock().unwrap();
                if f.0 != start_ms {
                    f.0 = start_ms;
                    f.1.push(now.saturating_sub(start_ms));
                    println!("{:>7}ms  仮  {text}", now);
                }
            }
            Event::Final(u) => {
                println!("{:>7}ms  確定 [{}-{}] {:?} {}: {}", now, clock(u.start_ms), clock(u.end_ms), u.source, default_label(u.speaker), u.text);
                lat.lock().unwrap().push(now.saturating_sub(u.end_ms));
            }
            Event::Retract(i) => println!("{now:>7}ms  重複を取り消し #{i}"),
            Event::Merge(a, b) => println!("{now:>7}ms  参加者をまとめる {a}->{b}"),
            _ => {}
        }
    })
    .unwrap();
    let med = |mut v: Vec<u64>| { v.sort(); (v.get(v.len() / 2).copied(), v.last().copied()) };
    println!("最初の仮表示まで(発話開始から・約0.3秒の先行音を含む) 中央値/最大 {:?}", med(first.into_inner().unwrap().1));
    println!("発言終了の判定から確定まで 中央値/最大 {:?}", med(lat.into_inner().unwrap()));
}
