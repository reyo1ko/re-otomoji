//! スピーカーから出た相手の声をマイクが拾い、同じ発言が2回載るのを防ぐ。
//! 時間が重なり、かつ文字の並びがよく似ている発言だけを重複とみなす。
use std::collections::{HashMap, VecDeque};

/// これ未満の文字数は「はい」など偶然の一致が多いので、重複とみなさない。
const MIN_CHARS: usize = 3;
/// これ未満の短い文は、完全に一致したときだけ重複とみなす。
const SHORT: usize = 6;
const SIMILAR: f32 = 0.6;
/// 回り込みの遅れと、発言の区切り位置のずれを許す幅。
const SLACK_MS: u64 = 800;
const KEEP_MS: u64 = 40_000;

struct Item {
    id: u64,
    start: u64,
    end: u64,
    text: String,
}

#[derive(Default)]
pub struct Recent {
    mic: VecDeque<Item>,
    pc: VecDeque<Item>,
    partial: Option<Item>,
}

impl Recent {
    pub fn set_partial(&mut self, start: u64, end: u64, text: &str) {
        self.partial = Some(Item { id: 0, start, end, text: text.into() });
    }

    pub fn add_mic(&mut self, id: u64, start: u64, end: u64, text: &str) {
        self.mic.push_back(Item { id, start, end, text: text.into() });
        self.mic.retain(|i| i.end + KEEP_MS > end);
    }

    /// PC側の発言を記録し、先に載せてしまったマイク側の重複の番号を返す。
    pub fn add_pc(&mut self, start: u64, end: u64, text: &str) -> Vec<u64> {
        self.partial = None;
        self.pc.push_back(Item { id: 0, start, end, text: text.into() });
        self.pc.retain(|i| i.end + KEEP_MS > end);
        let pc = &self.pc;
        let (dup, keep) = std::mem::take(&mut self.mic).into_iter().partition::<VecDeque<_>, _>(|m| covered(m.start, m.end, &m.text, pc.iter()));
        self.mic = keep;
        dup.into_iter().map(|d| d.id).collect()
    }

    pub fn is_echo(&self, start: u64, end: u64, text: &str) -> bool {
        covered(start, end, text, self.pc.iter().chain(&self.partial))
    }
}

/// マイクの文が、同じ時間帯のPC側の文にほぼ含まれているか。
/// 区切り位置が音源ごとに違うので、重なるPC側の文をつなげて比べる。
fn covered<'a>(start: u64, end: u64, text: &str, pc: impl Iterator<Item = &'a Item>) -> bool {
    let mine = letters(text);
    if mine.len() < MIN_CHARS {
        return false;
    }
    let other: Vec<char> = pc
        .filter(|i| i.start < end + SLACK_MS && start < i.end + SLACK_MS)
        .flat_map(|i| letters(&i.text))
        .collect();
    let mut pairs: HashMap<[char; 2], usize> = HashMap::new();
    for w in other.windows(2) {
        *pairs.entry([w[0], w[1]]).or_default() += 1;
    }
    let hit = mine
        .windows(2)
        .filter(|w| pairs.get_mut(&[w[0], w[1]]).is_some_and(|n| std::mem::replace(n, n.saturating_sub(1)) > 0))
        .count();
    let need = if mine.len() < SHORT { 1.0 } else { SIMILAR };
    hit as f32 / (mine.len() - 1) as f32 >= need
}

fn letters(s: &str) -> Vec<char> {
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    const T: &str = "来週の水曜日までに見積もりを送ります。";

    #[test]
    fn echo_is_detected_in_either_order() {
        let mut r = Recent::default();
        assert!(r.add_pc(1000, 4000, T).is_empty());
        assert!(r.is_echo(1200, 4200, "来週の水曜までに見積もりを送ります"));

        let mut r = Recent::default();
        r.add_mic(7, 1200, 4200, "来週の水曜日までに見積もり送ります");
        assert_eq!(r.add_pc(1000, 4000, T), [7]);
    }

    #[test]
    fn real_speech_is_kept() {
        let mut r = Recent::default();
        r.add_pc(1000, 4000, T);
        // 別の内容を同時に話した
        assert!(!r.is_echo(1200, 4200, "すみません、少し音が遠いようです"));
        // 同じ文を後から復唱した
        assert!(!r.is_echo(9000, 12000, T));
        // 短い相づち
        r.add_pc(4500, 5000, "はい。");
        assert!(!r.is_echo(4600, 5100, "はい"));
        assert!(!r.is_echo(1200, 2000, "来週ね"));
    }

    #[test]
    fn short_echo_needs_exact_match() {
        let mut r = Recent::default();
        r.add_pc(0, 1400, "田中です。");
        assert!(r.is_echo(120, 1500, "田中です"));
        assert!(!r.is_echo(120, 1500, "山中です"));
    }

    #[test]
    fn echo_spanning_two_segments() {
        let mut r = Recent::default();
        r.add_pc(0, 2000, "予算の件ですが、");
        r.add_pc(2100, 5000, "来月から増額になります。");
        assert!(r.is_echo(100, 5100, "予算の件ですが来月から増額になります"));
    }
}
