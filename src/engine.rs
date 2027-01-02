//! 録音から「話者付きの文」までの処理。すべてこのPC内で完結し、通信は行わない。
//!
//! 音源ごとの録音スレッドが発言を切り出し、認識スレッド1本が順に処理する。
//! 話している途中は軽いモデルで仮の文を出し、発言が終わったら高精度なモデルで確定する。
use crate::{
    audio::{self, Control},
    dedup,
    model::{SELF_SPEAKER, Source, SpeakerId, Utterance},
    models::Models,
    segment::{Event as Seg, RATE, Segmenter, WINDOW},
    speaker::Clusterer,
};
use anyhow::{Result, anyhow};
use crossbeam_channel::{Receiver, Sender, unbounded};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig,
    VadModelConfig, VoiceActivityDetector,
};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Condvar, Mutex, atomic::Ordering::Relaxed},
    thread::JoinHandle,
    time::Instant,
};

#[derive(Debug)]
pub enum Event {
    /// 話している途中の仮の文。空文字なら表示を消す。
    Partial { source: Source, start_ms: u64, text: String },
    Final(Utterance),
    /// 相手の声がマイクに回り込んだ重複と分かった発言を取り消す。
    Retract(u64),
    /// 同じ人と分かった参加者をまとめる。
    Merge(SpeakerId, SpeakerId),
    Status(Source, Option<String>),
    Fatal(String),
    /// 停止後、残りの音声をすべて処理し終えた。
    Finished,
}

pub enum Command {
    Merge(SpeakerId, SpeakerId),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub mic: Option<Option<String>>,
    pub pc: Option<Option<String>>,
    /// マイクの声も参加者ごとに分ける(対面や、会議室から複数人で参加する場合)。
    pub split_mic: bool,
    pub max_speakers: usize,
    pub threads: i32,
}

struct Job {
    source: Source,
    start: u64,
    samples: Vec<f32>,
}

#[derive(Default)]
struct Queue {
    finals: VecDeque<Job>,
    partials: [Option<Job>; 2],
    open_sources: usize,
}

#[derive(Default)]
struct Shared {
    q: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    /// 音源が1つ終わった。すべて終わると認識スレッドも終わる。
    fn close_source(&self) {
        if let Ok(mut q) = self.q.lock() {
            q.open_sources -= 1;
        }
        self.wake.notify_one();
    }
}

/// 読み込み済みの認識モデル。読み込みに数秒かかるため、会議をまたいで使い回す。
pub struct Recognizers {
    accurate: OfflineRecognizer,
    fast: OfflineRecognizer,
    speaker: SpeakerEmbeddingExtractor,
}

impl Recognizers {
    pub fn load(m: &Models, threads: i32) -> Result<Self> {
        let s = |p: &Path| Some(p.to_string_lossy().into_owned());
        let transducer = |dir: &str, dec: &str, ty: Option<&str>| {
            let mut c = OfflineRecognizerConfig::default();
            c.model_config.transducer.encoder = s(&m.path(&format!("{dir}/encoder.int8.onnx")));
            c.model_config.transducer.decoder = s(&m.path(&format!("{dir}/{dec}")));
            c.model_config.transducer.joiner = s(&m.path(&format!("{dir}/joiner.int8.onnx")));
            c.model_config.tokens = s(&m.path(&format!("{dir}/tokens.txt")));
            c.model_config.model_type = ty.map(Into::into);
            c.model_config.num_threads = threads;
            OfflineRecognizer::create(&c).ok_or_else(|| anyhow!("音声認識モデル({dir})を読み込めません"))
        };
        Ok(Self {
            accurate: transducer("final", "decoder.int8.onnx", Some("nemo_transducer"))?,
            fast: transducer("partial", "decoder.onnx", None)?,
            speaker: SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
                model: s(&m.path("speaker/campplus.onnx")),
                num_threads: 2,
                ..Default::default()
            })
            .ok_or_else(|| anyhow!("話者識別モデルを読み込めません"))?,
        })
    }

    pub fn accurate(&self, x: &[f32]) -> String {
        decode(&self.accurate, x)
    }
    pub fn fast(&self, x: &[f32]) -> String {
        decode(&self.fast, x)
    }
    /// 声の特徴。1秒未満では信頼できないため None。
    pub fn embed(&self, x: &[f32]) -> Option<Vec<f32>> {
        if x.len() < RATE {
            return None;
        }
        let s = self.speaker.create_stream()?;
        s.accept_waveform(RATE as i32, x);
        s.input_finished();
        self.speaker.compute(&s)
    }
}

/// これより短い音は無音を足して認識する。短すぎる音を渡すと、モデルの実行でアプリごと落ちるため。
const MIN_DECODE: usize = RATE / 2;

fn decode(r: &OfflineRecognizer, x: &[f32]) -> String {
    let s = r.create_stream();
    if x.len() < MIN_DECODE {
        let mut padded = x.to_vec();
        padded.resize(MIN_DECODE, 0.0);
        s.accept_waveform(RATE as i32, &padded);
    } else {
        s.accept_waveform(RATE as i32, x);
    }
    r.decode(&s);
    s.get_result().map(|r| clean(&r.text)).unwrap_or_default()
}

/// 日本語の文字に挟まれた余分な空白と、先頭の句読点を取り除く。
fn clean(t: &str) -> String {
    let c: Vec<char> = t.trim().trim_start_matches(['、', '。', ' ']).chars().collect();
    c.iter()
        .enumerate()
        .filter(|(i, ch)| !(**ch == ' ' && (!c[i - 1].is_ascii() || c.get(i + 1).is_some_and(|n| !n.is_ascii()))))
        .map(|(_, ch)| *ch)
        .collect()
}

fn vad(m: &Models) -> Result<VoiceActivityDetector> {
    let mut c = VadModelConfig::default();
    c.silero_vad.model = Some(m.path("vad/silero_vad.onnx").to_string_lossy().into_owned());
    c.silero_vad.threshold = 0.5;
    c.silero_vad.min_silence_duration = 0.45;
    c.silero_vad.min_speech_duration = 0.2;
    c.silero_vad.window_size = WINDOW as i32;
    // 長い発言の区切りは Segmenter が静かな場所を選んで行う。
    c.silero_vad.max_speech_duration = 3600.0;
    c.sample_rate = RATE as i32;
    c.num_threads = 1;
    VoiceActivityDetector::create(&c, 60.0).ok_or_else(|| anyhow!("音声検出モデルを読み込めません"))
}

/// 検出器は話が途切れるまで音をため続ける。音楽などが鳴り続けてもメモリが増え続けないよう、
/// この長さを超えたら次の区切りで空にする。
const VAD_LIMIT: usize = RATE * 300;

/// 1つの音源の音を受け取り、発言に区切って認識待ちの列へ入れる。
struct Feeder {
    source: Source,
    vad: VoiceActivityDetector,
    seg: Segmenter,
    pending: Vec<f32>,
    since_partial: usize,
    /// 途切れずに続いている話の長さ。
    voiced: usize,
    shared: Arc<Shared>,
}

impl Feeder {
    fn new(source: Source, m: &Models, shared: Arc<Shared>) -> Result<Self> {
        // ここで失敗すると Drop が動かないので、音源の数を自分で減らす。減らさないと会議を終了できなくなる。
        let vad = vad(m).inspect_err(|_| shared.close_source())?;
        Ok(Self { source, vad, seg: Segmenter::new(), pending: vec![], since_partial: 0, voiced: 0, shared })
    }

    fn push(&mut self, x: &[f32]) {
        self.pending.extend_from_slice(x);
        let n = self.pending.len() / WINDOW * WINDOW;
        let ready: Vec<f32> = self.pending.drain(..n).collect();
        for w in ready.as_chunks::<WINDOW>().0 {
            self.vad.accept_waveform(w);
            let voiced = self.vad.detected();
            while !self.vad.is_empty() {
                self.vad.pop();
            }
            let ev = self.seg.push(w, voiced);
            self.since_partial += WINDOW;
            self.voiced = if voiced { self.voiced + WINDOW } else { 0 };
            if self.voiced > VAD_LIMIT && matches!(ev, Some(Seg::Final { .. })) {
                self.vad.reset();
                self.voiced = 0;
            }
            self.handle(ev);
        }
    }

    /// PCのスリープなどで長く途切れたとき、音を処理せずに時刻だけ進める。
    fn skip(&mut self, samples: u64) {
        let ev = self.seg.finish();
        self.handle(ev);
        self.seg.skip(samples);
    }

    fn handle(&mut self, ev: Option<Seg>) {
        match ev {
            Some(Seg::Final { start, samples }) => {
                let mut q = self.shared.q.lock().unwrap();
                q.partials[self.source as usize] = None;
                q.finals.push_back(Job { source: self.source, start, samples });
                self.shared.wake.notify_one();
            }
            // 0.25秒ぶん音が増えるごとに仮の文を更新する。処理が遅れたら最新だけを残す。
            Some(Seg::Partial) if self.since_partial >= RATE / 4 => {
                self.since_partial = 0;
                if let Some((start, x)) = self.seg.current()
                    && x.len() >= RATE * 4 / 5
                {
                    let job = Job { source: self.source, start, samples: x.to_vec() };
                    self.shared.q.lock().unwrap().partials[self.source as usize] = Some(job);
                    self.shared.wake.notify_one();
                }
            }
            _ => {}
        }
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        let ev = self.seg.finish();
        self.handle(ev);
        self.shared.close_source();
    }
}

pub struct Engine {
    pub ctl: Arc<Control>,
    pub events: Receiver<Event>,
    pub commands: Sender<Command>,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    pub fn start(
        models: Arc<Models>,
        rec: Arc<Recognizers>,
        opt: Options,
        notify: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Result<Self> {
        let (tx, events) = unbounded();
        let (commands, crx) = unbounded();
        let ctl = Arc::new(Control::default());
        let shared = Arc::new(Shared::default());
        let origin = Instant::now();
        let mut threads = vec![];
        let sources = [(Source::Mic, opt.mic.clone()), (Source::Pc, opt.pc.clone())];
        shared.q.lock().unwrap().open_sources = sources.iter().filter(|s| s.1.is_some()).count();
        for (source, dev) in sources {
            let Some(dev) = dev else { continue };
            let (models, shared, ctl, tx, notify) =
                (models.clone(), shared.clone(), ctl.clone(), tx.clone(), notify.clone());
            threads.push(std::thread::Builder::new().name(format!("capture-{source:?}")).spawn(move || {
                let send = |e| {
                    let _ = tx.send(e);
                    notify();
                };
                let r = Feeder::new(source, &models, shared).and_then(|mut f| {
                    audio::capture(source, dev, ctl, origin, |x| match x {
                        audio::Sound::Samples(x) => f.push(x),
                        audio::Sound::Gap(n) => f.skip(n),
                    }, |s| send(Event::Status(source, s)))
                });
                if let Err(e) = r {
                    send(Event::Fatal(format!("録音を続けられません: {e}")));
                }
            })?);
        }
        threads.push(std::thread::Builder::new().name("recognize".into()).spawn(move || {
            recognize(&shared, &rec, &opt, &crx, |e| {
                let _ = tx.send(e);
                notify();
            })
        })?);
        Ok(Self { ctl, events, commands, threads })
    }

    /// 録音を止める。残りの音声の処理が終わると `Event::Finished` が届く。
    pub fn stop(&self) {
        self.ctl.stop.store(true, Relaxed);
    }

    /// 認識スレッドが `Event::Finished` を送らずに終わったか。このままだと会議を終了できない。
    pub fn is_dead(&self) -> bool {
        self.threads.last().is_some_and(|t| t.is_finished()) && self.events.is_empty()
    }

    /// 録音も認識もせず、渡したイベントだけが届く。画面側のテストに使う。
    #[cfg(test)]
    pub fn fake() -> (Self, Sender<Event>) {
        let (tx, events) = unbounded();
        let (commands, _) = unbounded();
        let t = tx.clone();
        // 本物と同じく、止めるまで終わらないスレッドを持つ。
        let ctl = Arc::new(Control::default());
        let c = ctl.clone();
        let th = std::thread::spawn(move || {
            while !c.stop.load(Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            drop(t);
        });
        (Self { ctl, events, commands, threads: vec![th] }, tx)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn ms(samples: u64) -> u64 {
    samples * 1000 / RATE as u64
}

fn recognize(shared: &Shared, rec: &Recognizers, opt: &Options, cmd: &Receiver<Command>, emit: impl Fn(Event)) {
    let mut clusters = Clusterer::new(opt.max_speakers);
    let mut recent = dedup::Recent::default();
    let mut next_id = 1;
    loop {
        let (job, is_final) = {
            let mut q = shared.q.lock().unwrap();
            loop {
                if let Some(j) = q.finals.pop_front() {
                    break (j, true);
                }
                // 待っている音源のうち、先に話し始めたほうから処理する。
                let first = (0..2).filter(|i| q.partials[*i].is_some()).min_by_key(|i| q.partials[*i].as_ref().unwrap().start);
                if let Some(i) = first {
                    break (q.partials[i].take().unwrap(), false);
                }
                if q.open_sources == 0 {
                    emit(Event::Finished);
                    return;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        for Command::Merge(a, b) in cmd.try_iter() {
            clusters.merge(a, b);
        }
        let (start_ms, end_ms) = (ms(job.start), ms(job.start + job.samples.len() as u64));
        let source = job.source;
        // オンライン会議ではスピーカーの音をマイクが拾うことがある。両方録音しているときだけ調べる。
        let both = opt.mic.is_some() && opt.pc.is_some();
        if !is_final {
            let text = rec.fast(&job.samples);
            if both && source == Source::Pc {
                recent.set_partial(start_ms, end_ms, &text);
            }
            let echo = both && source == Source::Mic && recent.is_echo(start_ms, end_ms, &text);
            emit(Event::Partial { source, start_ms, text: if echo { String::new() } else { text } });
            continue;
        }
        let text = rec.accurate(&job.samples);
        // 仮の文は、確定した文と入れ替わる瞬間まで残す。先に消すと画面がちらつく。
        let clear = || emit(Event::Partial { source, start_ms, text: String::new() });
        if text.chars().filter(|c| c.is_alphanumeric()).count() == 0 {
            clear();
            continue;
        }
        let id = next_id;
        next_id += 1;
        if both {
            match source {
                Source::Mic if recent.is_echo(start_ms, end_ms, &text) => {
                    clear();
                    continue;
                }
                Source::Mic => recent.add_mic(id, start_ms, end_ms, &text),
                Source::Pc => {
                    for dup in recent.add_pc(start_ms, end_ms, &text) {
                        emit(Event::Retract(dup));
                    }
                }
            }
        }
        let speaker = if source == Source::Mic && !opt.split_mic {
            SELF_SPEAKER
        } else {
            let a = clusters.assign(rec.embed(&job.samples), start_ms, end_ms);
            if let Some((from, to)) = a.merged {
                emit(Event::Merge(from, to));
            }
            a.speaker
        };
        clear();
        emit(Event::Final(Utterance { id, source, speaker, start_ms, end_ms, text }));
    }
}

/// 録音の代わりに手元の音声を流し込む。動作確認と性能計測に使う。
/// `realtime` なら実時間の速さで流し、そうでなければ一気に処理する。
pub fn run_samples(
    models: &Models,
    rec: &Recognizers,
    opt: &Options,
    inputs: Vec<(Source, Vec<f32>)>,
    realtime: bool,
    emit: impl Fn(Event) + Sync,
) -> Result<()> {
    let shared = Arc::new(Shared::default());
    shared.q.lock().unwrap().open_sources = inputs.len();
    let mut feeders = vec![];
    for (s, x) in inputs {
        feeders.push((Feeder::new(s, models, shared.clone())?, x));
    }
    let (_tx, rx) = unbounded();
    std::thread::scope(|sc| {
        for (mut f, x) in feeders {
            sc.spawn(move || {
                let t = Instant::now();
                for (i, c) in x.chunks(RATE / 50).enumerate() {
                    f.push(c);
                    if realtime {
                        let due = std::time::Duration::from_millis(20 * (i as u64 + 1));
                        std::thread::sleep(due.saturating_sub(t.elapsed()));
                    }
                }
            });
        }
        recognize(&shared, rec, opt, &rx, emit);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn clean_removes_spaces_only_between_japanese() {
        assert_eq!(super::clean(" 、今日は 良い 天気 "), "今日は良い天気");
        assert_eq!(super::clean("Claude Code を使う"), "Claude Codeを使う");
        assert_eq!(super::clean(""), "");
    }
}
