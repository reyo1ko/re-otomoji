//! 音声認識モデルの比較。
//! 使い方: bench_asr <haas|haas-intended|parakeet|reazon|sense> <モデルフォルダ> <FLEURS tsv> <wavフォルダ> <件数> <スレッド数>
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig};
use std::{path::Path, time::Instant};

fn load(p: &Path) -> (i32, Vec<f32>) {
    let mut r = hound::WavReader::open(p).unwrap();
    let s = r.spec();
    let v = match s.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().map(|x| x.unwrap()).collect(),
        hound::SampleFormat::Int => r.samples::<i16>().map(|x| x.unwrap() as f32 / 32768.0).collect(),
    };
    (s.sample_rate as i32, v)
}
fn norm(s: &str) -> Vec<char> {
    s.chars()
        .map(|c| if ('！'..='～').contains(&c) { char::from_u32(c as u32 - 0xFEE0).unwrap() } else { c })
        .flat_map(|c| c.to_lowercase())
        .filter(|c| c.is_alphanumeric())
        .collect()
}
fn dist(a: &[char], b: &[char]) -> usize {
    let mut d: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut prev = d[0];
        d[0] = i;
        for j in 1..=b.len() {
            let t = d[j];
            d[j] = (d[j] + 1).min(d[j - 1] + 1).min(prev + usize::from(a[i - 1] != b[j - 1]));
            prev = t;
        }
    }
    d[b.len()]
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = |f: &str| Some(format!("{}/{f}", a[2]));
    let mut c = OfflineRecognizerConfig::default();
    c.model_config.tokens = p("tokens.txt");
    c.model_config.num_threads = a[6].parse().unwrap();
    let mode = if a[1] == "haas-intended" { "intended" } else { "verbatim" };
    match a[1].as_str() {
        "haas" | "haas-intended" => {
            c.model_config.transducer.encoder = p("encoder.int8.onnx");
            c.model_config.transducer.decoder = p("decoder.int8.onnx");
            c.model_config.transducer.joiner = p("joiner.int8.onnx");
            c.model_config.model_type = Some("nemo_transducer".into());
        }
        "parakeet" => c.model_config.nemo_ctc.model = p("model.int8.onnx"),
        "reazon" => {
            c.model_config.transducer.encoder = p("encoder-epoch-99-avg-1.int8.onnx");
            c.model_config.transducer.decoder = p("decoder-epoch-99-avg-1.onnx");
            c.model_config.transducer.joiner = p("joiner-epoch-99-avg-1.int8.onnx");
        }
        _ => {
            c.model_config.sense_voice.model = p("model.int8.onnx");
            c.model_config.sense_voice.language = Some("ja".into());
            c.model_config.sense_voice.use_itn = true;
        }
    }
    let t = Instant::now();
    let rec = OfflineRecognizer::create(&c).expect("model");
    println!("{} load {:.1}s", a[1], t.elapsed().as_secs_f32());
    let run = |sr: i32, w: &[f32]| {
        let s = rec.create_stream();
        if a[1].starts_with("haas") { s.set_option("mode", mode); }
        s.accept_waveform(sr, w);
        rec.decode(&s);
        s.get_result().map(|r| r.text).unwrap_or_default()
    };
    let (mut e, mut n, mut audio, mut cpu) = (0, 0, 0.0, 0.0);
    let tsv = std::fs::read_to_string(&a[3]).unwrap();
    let mut long = vec![];
    for (i, l) in tsv.lines().take(a[5].parse().unwrap()).enumerate() {
        let f: Vec<&str> = l.split('\t').collect();
        let (sr, w) = load(&Path::new(&a[4]).join(f[1]));
        let t = Instant::now();
        let h = run(sr, &w);
        cpu += t.elapsed().as_secs_f32();
        audio += w.len() as f32 / sr as f32;
        if i < 3 { println!("  REF {}\n  HYP {}", f[2], h); }
        let (r, h) = (norm(f[2]), norm(&h));
        e += dist(&r, &h);
        n += r.len();
        if long.len() < 16000 * 20 { long.extend(w); }
    }
    println!("{} CER {:.2}% RTF {:.3}", a[1], 100.0 * e as f32 / n as f32, cpu / audio);
    for s in [1, 3, 6, 10, 15] {
        let t = Instant::now();
        for _ in 0..3 { run(16000, &long[..16000 * s]); }
        print!("  {s}s->{:.0}ms", t.elapsed().as_secs_f32() * 1000.0 / 3.0);
    }
    println!();
}
