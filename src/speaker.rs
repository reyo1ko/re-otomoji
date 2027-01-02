//! 声の特徴(埋め込みベクトル)をもとに、参加者をその場で分ける。
//! 声の特徴は個人を識別しうる情報なので、メモリ上だけで扱い、保存も送信もしない。
use crate::model::SpeakerId;

/// これ以上似ていれば同じ人とみなす。Common Voice日本語での計測から決めた(docs/SPEC.md)。
pub const SAME: f32 = 0.45;
/// 参加者どうしがこれ以上似てきたら、同じ人を2人に分けていたとみなしてまとめる。
const MERGE: f32 = 0.70;
/// これより短い発言は特徴が不安定なので、新しい参加者を作らない。
const MIN_NEW_MS: u64 = 1500;

struct Cluster {
    id: SpeakerId,
    sum: Vec<f32>,
    weight: f32,
}

#[derive(Default)]
pub struct Clusterer {
    clusters: Vec<Cluster>,
    next: SpeakerId,
    last: Option<(SpeakerId, u64)>,
    /// 参加者数の上限。0なら自動。
    pub max: usize,
}

pub struct Assigned {
    pub speaker: SpeakerId,
    /// まとめた参加者 (元, 先)。
    pub merged: Option<(SpeakerId, SpeakerId)>,
}

impl Clusterer {
    pub fn new(max: usize) -> Self {
        Self { max, next: 1, ..Default::default() }
    }

    /// 発言を参加者に割り当てる。`emb` は短すぎて特徴が取れなかった場合 None。
    pub fn assign(&mut self, emb: Option<Vec<f32>>, start_ms: u64, end_ms: u64) -> Assigned {
        let speaker = self.pick(emb, start_ms, end_ms - start_ms);
        self.last = Some((speaker, end_ms));
        let merged = self.merge_similar();
        let speaker = merged.filter(|m| m.0 == speaker).map_or(speaker, |m| m.1);
        Assigned { speaker, merged }
    }

    /// 利用者が画面で2人をまとめたときに、以後の判定にも反映する。
    pub fn merge(&mut self, from: SpeakerId, to: SpeakerId) {
        let Some(i) = self.clusters.iter().position(|c| c.id == from) else { return };
        let f = self.clusters.remove(i);
        if let Some(t) = self.clusters.iter_mut().find(|c| c.id == to) {
            if t.sum.is_empty() {
                t.sum = f.sum;
            } else {
                t.sum.iter_mut().zip(&f.sum).for_each(|(a, b)| *a += b);
            }
            t.weight += f.weight;
        } else {
            self.clusters.push(Cluster { id: to, ..f });
        }
        if let Some(l) = &mut self.last
            && l.0 == from
        {
            l.0 = to;
        }
    }

    fn pick(&mut self, emb: Option<Vec<f32>>, start_ms: u64, len: u64) -> SpeakerId {
        let Some(mut e) = emb else {
            // 「はい」などの短い相づちは、直前の話者が続けた可能性が高い。
            return match self.last {
                Some((s, end)) if start_ms < end + 3000 => s,
                _ if self.clusters.is_empty() => self.create(vec![], 0.0),
                _ => self.clusters[0].id,
            };
        };
        normalize(&mut e);
        let w = len as f32 / 1000.0;
        // 短い相づちだけで作った仮の参加者は、最初に特徴が取れた声に割り当てる。
        if let Some(c) = self.clusters.iter_mut().find(|c| c.sum.is_empty()) {
            c.sum = e.iter().map(|x| x * w).collect();
            c.weight = w;
            return c.id;
        }
        let best = self
            .clusters
            .iter()
            .enumerate()
            .map(|(i, c)| (i, cosine(&c.sum, &e)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let full = self.max > 0 && self.clusters.len() >= self.max;
        match best {
            Some((i, s)) if s >= SAME => {
                let c = &mut self.clusters[i];
                c.sum.iter_mut().zip(&e).for_each(|(a, b)| *a += b * w);
                c.weight += w;
                c.id
            }
            // 確信がない割り当てでは、参加者の特徴を更新しない。
            Some((i, _)) if full || len < MIN_NEW_MS => self.clusters[i].id,
            _ => self.create(e.iter().map(|x| x * w).collect(), w),
        }
    }

    fn create(&mut self, sum: Vec<f32>, weight: f32) -> SpeakerId {
        let id = self.next;
        self.next += 1;
        self.clusters.push(Cluster { id, sum, weight });
        id
    }

    fn merge_similar(&mut self) -> Option<(SpeakerId, SpeakerId)> {
        for i in 0..self.clusters.len() {
            for j in 0..i {
                let (a, b) = (&self.clusters[j], &self.clusters[i]);
                if a.sum.len() == b.sum.len() && !a.sum.is_empty() && cosine(&a.sum, &b.sum) >= MERGE {
                    let (to, from) = (a.id.min(b.id), a.id.max(b.id));
                    self.merge(from, to);
                    return Some((from, to));
                }
            }
        }
        None
    }
}

fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    v.iter_mut().for_each(|x| *x /= n);
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let n = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    d / (n(a) * n(b)).max(1e-9)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [f32; 3] = [1.0, 0.1, 0.0];
    const B: [f32; 3] = [0.0, 1.0, 0.1];
    const C: [f32; 3] = [0.1, 0.0, 1.0];

    fn say(c: &mut Clusterer, e: Option<[f32; 3]>, t: u64, len: u64) -> SpeakerId {
        c.assign(e.map(|e| e.to_vec()), t, t + len).speaker
    }

    #[test]
    fn separates_and_recognizes_again() {
        let mut c = Clusterer::new(0);
        assert_eq!(say(&mut c, Some(A), 0, 3000), 1);
        assert_eq!(say(&mut c, Some(B), 4000, 3000), 2);
        assert_eq!(say(&mut c, Some(C), 8000, 3000), 3);
        assert_eq!(say(&mut c, Some(A), 12000, 3000), 1);
    }

    #[test]
    fn short_voice_never_creates_a_speaker() {
        let mut c = Clusterer::new(0);
        say(&mut c, Some(A), 0, 3000);
        assert_eq!(say(&mut c, Some(B), 4000, 800), 1);
        assert_eq!(say(&mut c, None, 5000, 300), 1);
    }

    #[test]
    fn first_short_reply_is_adopted_by_first_real_voice() {
        let mut c = Clusterer::new(0);
        assert_eq!(say(&mut c, None, 0, 300), 1);
        assert_eq!(say(&mut c, Some(A), 9000, 3000), 1);
        assert_eq!(say(&mut c, Some(B), 13000, 3000), 2);
    }

    #[test]
    fn respects_max() {
        let mut c = Clusterer::new(2);
        say(&mut c, Some(A), 0, 3000);
        say(&mut c, Some(B), 4000, 3000);
        assert!(say(&mut c, Some(C), 8000, 3000) <= 2);
    }

    #[test]
    fn user_merge_applies_to_later_speech() {
        let mut c = Clusterer::new(0);
        say(&mut c, Some(A), 0, 3000);
        say(&mut c, Some(B), 4000, 3000);
        c.merge(2, 1);
        assert_eq!(say(&mut c, Some(B), 8000, 3000), 1);
        // 欠番は再利用しない。
        assert_eq!(say(&mut c, Some(C), 12000, 3000), 3);
    }
}
