//! 話者分離の精度を測る。Common Voice の複数話者を会話のように交互に並べ、割り当てが正しかった割合を出す。
//! 使い方: bench_diarize <Common Voice tsv> <mp3フォルダ> <人数>
use re_otomoji::{engine::Recognizers, models::Models, speaker::Clusterer};
use std::collections::BTreeMap;
use symphonia::core::{audio::SampleBuffer, codecs::DecoderOptions, io::MediaSourceStream, probe::Hint};

fn mp3(p: &std::path::Path) -> Option<Vec<f32>> {
    let f = MediaSourceStream::new(Box::new(std::fs::File::open(p).ok()?), Default::default());
    let mut fmt = symphonia::default::get_probe().format(Hint::new().with_extension("mp3"), f, &Default::default(), &Default::default()).ok()?.format;
    let mut dec = symphonia::default::get_codecs().make(&fmt.default_track()?.codec_params, &DecoderOptions::default()).ok()?;
    let (mut out, mut sr) = (vec![], 0);
    while let Ok(pk) = fmt.next_packet() {
        if let Ok(b) = dec.decode(&pk) {
            sr = b.spec().rate;
            let ch = b.spec().channels.count();
            let mut sb = SampleBuffer::<f32>::new(b.capacity() as u64, *b.spec());
            sb.copy_interleaved_ref(b);
            out.extend(sb.samples().iter().step_by(ch));
        }
    }
    // 32kHz/48kHz を平均で16kHzに落とす。
    Some(out.chunks_exact((sr / 16000).max(1) as usize).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect())
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n: usize = a[3].parse().unwrap();
    let rec = Recognizers::load(&Models::locate().unwrap(), 2).unwrap();
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for l in std::fs::read_to_string(&a[1]).unwrap().lines().skip(1) {
        let f: Vec<&str> = l.split('\t').collect();
        by.entry(f[0].into()).or_default().push(f[1].into());
    }
    let people: Vec<_> = by.into_values().filter(|v| v.len() >= 6).collect();
    let (mut sum, mut made, mut groups) = (0.0, 0, 0);
    for g in people.chunks_exact(n).take(10) {
        let mut c = Clusterer::new(0);
        let (mut t, mut got) = (0, vec![]);
        for turn in 0..6 * n {
            // 単純な順番にならないよう、話す順を回ごとにずらす。
            let who = (turn * (1 + turn / n % 2) + turn / n) % n;
            let Some(w) = mp3(&std::path::Path::new(&a[2]).join(&g[who][turn / n])) else { continue };
            let len = w.len() as u64 / 16;
            let r = c.assign(rec.embed(&w), t, t + len);
            if let Some((x, y)) = r.merged {
                got.iter_mut().for_each(|p: &mut (usize, u32)| if p.1 == x { p.1 = y });
            }
            got.push((who, r.speaker));
            t += len + 500;
        }
        // 各クラスタを、最も多く含まれる人に対応させる(1人1クラスタ)。
        let mut pairs: BTreeMap<(usize, u32), usize> = BTreeMap::new();
        got.iter().for_each(|p| *pairs.entry(*p).or_default() += 1);
        let mut v: Vec<_> = pairs.into_iter().collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.1));
        let (mut used, mut ids, mut ok) = (vec![], vec![], 0);
        for ((w, s), k) in v {
            if !used.contains(&w) && !ids.contains(&s) { used.push(w); ids.push(s); ok += k; }
        }
        let mut u: Vec<_> = got.iter().map(|p| p.1).collect();
        u.sort(); u.dedup();
        sum += ok as f32 / got.len() as f32;
        made += u.len();
        groups += 1;
    }
    println!("{n}人 x {groups}組: 正しい割り当て {:.1}%  検出人数の平均 {:.1}", 100.0 * sum / groups as f32, made as f32 / groups as f32);
}
