//! 連続する音声を「発言」単位に切り分ける。
//!
//! 音声検出器(VAD)の判定だけを受け取り、切り分けの規則はここに閉じ込める。
//! こうすると音声モデルなしで規則を単体テストできる。

pub const RATE: usize = 16_000;
/// VADに一度に渡すサンプル数(32ms)。Silero VADの固定値。
pub const WINDOW: usize = 512;
/// 話し始めの子音が欠けないよう、検出前の音を含める長さ。
const PREROLL: usize = RATE * 3 / 10;
/// 話し続けている場合に強制的に区切る長さ。長いほど精度は上がるが、確定が遅れる。
const MAX_LEN: usize = RATE * 14;
/// 強制的に区切るとき、この範囲で最も静かな場所を探す。
const CUT_SEARCH: usize = RATE * 4;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// 発言の途中経過を更新してよい。
    Partial,
    /// 発言が確定した。
    Final { start: u64, samples: Vec<f32> },
}

#[derive(Default)]
pub struct Segmenter {
    buf: Vec<f32>,
    /// buf先頭の、録音開始からのサンプル位置。
    start: u64,
    speaking: bool,
}

impl Segmenter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 話している途中の音声。
    pub fn current(&self) -> Option<(u64, &[f32])> {
        self.speaking.then_some((self.start, &self.buf[..]))
    }

    /// 1ウィンドウ分の音と、その時点でのVADの判定を渡す。
    pub fn push(&mut self, window: &[f32], voiced: bool) -> Option<Event> {
        self.buf.extend_from_slice(window);
        match (self.speaking, voiced) {
            (false, false) => {
                let over = self.buf.len().saturating_sub(PREROLL);
                self.buf.drain(..over);
                self.start += over as u64;
                None
            }
            (false, true) => {
                self.speaking = true;
                Some(Event::Partial)
            }
            (true, true) if self.buf.len() >= MAX_LEN => Some(self.cut(quietest(&self.buf))),
            (true, true) => Some(Event::Partial),
            (true, false) => {
                self.speaking = false;
                Some(self.cut(self.buf.len()))
            }
        }
    }

    /// 録音停止時に、話している途中の発言を確定する。
    pub fn finish(&mut self) -> Option<Event> {
        let was = std::mem::take(&mut self.speaking);
        was.then(|| self.cut(self.buf.len()))
    }

    /// 音の欠落(デバイスの切り替えなど)のぶん時刻を進める。
    pub fn skip(&mut self, samples: u64) {
        self.start += samples;
    }

    fn cut(&mut self, at: usize) -> Event {
        let rest = self.buf.split_off(at);
        let samples = std::mem::replace(&mut self.buf, rest);
        let start = self.start;
        self.start += samples.len() as u64;
        Event::Final { start, samples }
    }
}

/// 末尾 CUT_SEARCH の範囲で、100msの音量が最も小さい場所。単語の途中で切るのを避ける。
fn quietest(buf: &[f32]) -> usize {
    let w = RATE / 10;
    let from = buf.len().saturating_sub(CUT_SEARCH);
    (from..buf.len() - w)
        .step_by(w / 2)
        .min_by(|a, b| energy(&buf[*a..a + w]).total_cmp(&energy(&buf[*b..b + w])))
        .map_or(buf.len(), |i| i + w / 2)
}

pub fn energy(x: &[f32]) -> f32 {
    x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(s: &mut Segmenter, secs: f32, amp: f32, voiced: bool) -> Vec<(u64, usize)> {
        let n = (secs * RATE as f32) as usize / WINDOW;
        (0..n)
            .filter_map(|_| match s.push(&[amp; WINDOW], voiced) {
                Some(Event::Final { start, samples }) => Some((start, samples.len())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn silence_makes_no_segment_and_no_growth() {
        let mut s = Segmenter::new();
        assert!(feed(&mut s, 60.0, 0.0, false).is_empty());
        assert!(s.buf.len() <= PREROLL);
        assert!(s.current().is_none());
        assert!(s.finish().is_none());
    }

    #[test]
    fn time_moves_on_after_a_gap() {
        let mut s = Segmenter::new();
        feed(&mut s, 2.0, 0.5, true);
        assert!(s.finish().is_some());
        s.skip(100 * RATE as u64);
        feed(&mut s, 1.0, 0.5, true);
        let (start, _) = s.current().unwrap();
        assert!((101 * RATE as u64..=102 * RATE as u64).contains(&start), "{start}");
    }

    #[test]
    fn segment_includes_preroll() {
        let mut s = Segmenter::new();
        feed(&mut s, 2.0, 0.0, false);
        feed(&mut s, 1.0, 0.5, true);
        let f = feed(&mut s, 0.1, 0.0, false);
        assert_eq!(f.len(), 1);
        let speech_start = (2 * RATE / WINDOW * WINDOW) as u64;
        assert!(f[0].0 < speech_start && f[0].0 >= speech_start - PREROLL as u64);
    }

    #[test]
    fn long_speech_is_cut_at_quiet_point_without_losing_audio() {
        let mut s = Segmenter::new();
        let mut f = feed(&mut s, 11.0, 0.5, true);
        f.extend(feed(&mut s, 0.3, 0.001, true));
        f.extend(feed(&mut s, 5.0, 0.5, true));
        assert_eq!(f.len(), 1);
        let cut = f[0].1 as f32 / RATE as f32;
        assert!((10.9..11.4).contains(&cut), "{cut}");
        let Some(Event::Final { start, samples }) = s.finish() else { panic!() };
        assert_eq!(start, f[0].1 as u64);
        let total = [11.0f32, 0.3, 5.0].iter().map(|x| (x * RATE as f32) as usize / WINDOW * WINDOW).sum::<usize>();
        assert_eq!(f[0].1 + samples.len(), total);
    }
}
