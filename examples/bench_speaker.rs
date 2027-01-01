//! 話者埋め込みモデルの比較。Common Voice の client_id を正解話者として使う。
//! 使い方: bench_speaker <モデル.onnx> <Common Voice tsv> <mp3フォルダ>
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};
use std::{collections::BTreeMap, path::Path, time::Instant};
use symphonia::core::{audio::SampleBuffer, codecs::DecoderOptions, io::MediaSourceStream, probe::Hint};

fn mp3(p: &Path) -> Option<(i32, Vec<f32>)> {
    let f = MediaSourceStream::new(Box::new(std::fs::File::open(p).ok()?), Default::default());
    let mut h = Hint::new();
    h.with_extension("mp3");
    let mut fmt = symphonia::default::get_probe().format(&h, f, &Default::default(), &Default::default()).ok()?.format;
    let mut dec = symphonia::default::get_codecs().make(&fmt.default_track()?.codec_params, &DecoderOptions::default()).ok()?;
    let (mut out, mut sr) = (vec![], 0);
    while let Ok(pk) = fmt.next_packet() {
        if let Ok(b) = dec.decode(&pk) {
            sr = b.spec().rate as i32;
            let ch = b.spec().channels.count();
            let mut sb = SampleBuffer::<f32>::new(b.capacity() as u64, *b.spec());
            sb.copy_interleaved_ref(b);
            out.extend(sb.samples().iter().step_by(ch));
        }
    }
    Some((sr, out))
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let ex = SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
        model: Some(a[1].clone()), num_threads: 2, ..Default::default()
    }).expect("model");
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for l in std::fs::read_to_string(&a[2]).unwrap().lines().skip(1) {
        let f: Vec<&str> = l.split('\t').collect();
        by.entry(f[0].into()).or_default().push(f[1].into());
    }
    let mut embs = vec![];
    let (mut t, mut n) = (0.0, 0);
    for (k, (_, files)) in by.iter().filter(|x| x.1.len() >= 5).take(60).enumerate() {
        for f in files.iter().take(5) {
            let Some((sr, w)) = mp3(&Path::new(&a[3]).join(f)) else { continue };
            let t0 = Instant::now();
            let s = ex.create_stream().unwrap();
            s.accept_waveform(sr, &w);
            s.input_finished();
            if let Some(mut e) = ex.compute(&s) {
                let l = e.iter().map(|x| x * x).sum::<f32>().sqrt();
                e.iter_mut().for_each(|x| *x /= l);
                embs.push((k, e));
            }
            t += t0.elapsed().as_secs_f32();
            n += 1;
        }
    }
    let (mut same, mut diff) = (vec![], vec![]);
    for i in 0..embs.len() {
        for j in 0..i {
            let s: f32 = embs[i].1.iter().zip(&embs[j].1).map(|(a, b)| a * b).sum();
            if embs[i].0 == embs[j].0 { same.push(s) } else { diff.push(s) }
        }
    }
    let rate = |v: &Vec<f32>, f: &dyn Fn(f32) -> bool| 100.0 * v.iter().filter(|x| f(**x)).count() as f32 / v.len() as f32;
    println!("{} clips {n} same {} diff {} {:.0}ms/clip", a[1].rsplit('/').next().unwrap(), same.len(), diff.len(), t * 1000.0 / n as f32);
    for i in 4..16 {
        let th = i as f32 * 0.05;
        println!("  th {th:.2} 見逃し {:.1}% 誤一致 {:.1}%", rate(&same, &|x| x < th), rate(&diff, &|x| x >= th));
    }
}
