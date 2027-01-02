//! WASAPIによる録音。PC音声はループバック(スピーカーやイヤホンへ出ていく音)として取り込む。
//! 音声はメモリ上でのみ扱い、ファイルには書き出さない。
use crate::{model::Source, segment::RATE};
use anyhow::{Context, Result};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use wasapi::{AudioCaptureClient, AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

/// 録音スレッドと画面が共有する状態。
#[derive(Default)]
pub struct Control {
    pub stop: AtomicBool,
    pub paused: AtomicBool,
    level: [AtomicU32; 2],
}

impl Control {
    pub fn level(&self, s: Source) -> f32 {
        f32::from_bits(self.level[s as usize].load(Relaxed))
    }
    fn set_level(&self, s: Source, v: f32) {
        self.level[s as usize].store(v.to_bits(), Relaxed);
    }
}

fn direction(s: Source) -> Direction {
    match s {
        Source::Mic => Direction::Capture,
        Source::Pc => Direction::Render,
    }
}

pub fn devices(source: Source) -> Result<Vec<DeviceInfo>> {
    // COMの初期化はスレッドごとに必要なので、専用スレッドで列挙する。
    std::thread::spawn(move || {
        windows_core::init_mta()?;
        let list = DeviceEnumerator::new()?.get_device_collection(direction(source))?;
        let mut out = vec![];
        for i in 0..list.get_nbr_devices()? {
            // 情報を読めないデバイスが1つあっても、残りは選べるようにする。
            let Ok(d) = list.get_device_at_index(i) else { continue };
            if let (Ok(id), Ok(name)) = (d.get_id(), d.get_friendlyname()) {
                out.push(DeviceInfo { id, name });
            }
        }
        Ok(out)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("デバイス一覧の取得に失敗しました"))?
}

/// 録音スレッドから渡す音。
pub enum Sound<'a> {
    Samples(&'a [f32]),
    /// 音のない時間(サンプル数)。
    Gap(u64),
}

/// これより長い途切れ(PCのスリープなど)は、無音を作らずに時刻だけ進める。
const LONG_GAP: u64 = RATE as u64 * 5;

/// 録音中はPCが自動でスリープしないようにする。画面が消えるのは妨げない。
/// Windowsの仕様で、設定したスレッドが終わると元に戻る。
fn keep_awake() {
    use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
    // SAFETY: 引数は定数だけで、メモリを扱わない。
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
}

struct Stream {
    client: AudioClient,
    capture: AudioCaptureClient,
    id: String,
}

impl Stream {
    fn open(source: Source, id: Option<&str>) -> Result<Self> {
        let en = DeviceEnumerator::new()?;
        let dev = match id {
            Some(id) => en.get_device(id)?,
            None => en.get_default_device(direction(source))?,
        };
        let mut client = dev.get_iaudioclient()?;
        // Windows側の変換機能で、音声認識が求める16kHzモノラルに揃える。
        let fmt = WaveFormat::new(32, 32, SampleType::Float, RATE, 1, None);
        let mode = StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 10_000_000 };
        // 出力デバイスを Capture 方向で開くとループバック録音になる。
        client.initialize_client(&fmt, Direction::Capture, mode, None)?;
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;
        Ok(Self { client, capture, id: dev.get_id()? })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.client.stop_stream();
    }
}

/// `ctl.stop` が立つまで録音し、16kHzモノラルの音を `sink` に渡し続ける。
///
/// ループバックは何も再生されていない間データが来ない。そのままだと時刻がずれ、
/// 発言の終わりも検出できないため、実時間に足りない分は無音で埋める。
pub fn capture(
    source: Source,
    device: Option<String>,
    ctl: Arc<Control>,
    origin: Instant,
    mut sink: impl FnMut(Sound),
    status: impl Fn(Option<String>),
) -> Result<()> {
    windows_core::init_mta().context("COMの初期化に失敗しました")?;
    keep_awake();
    let mut stream: Option<Stream> = None;
    let mut produced: u64 = 0;
    let mut bytes: VecDeque<u8> = VecDeque::new();
    let mut samples: Vec<f32> = vec![];
    let mut checked = Instant::now();
    let mut retry_at = Instant::now();

    while !ctl.stop.load(Relaxed) {
        // 既定のデバイスを使う設定なら、イヤホンの抜き差しなどに追従する。
        if device.is_none() && checked.elapsed() > Duration::from_secs(1) {
            checked = Instant::now();
            let now = DeviceEnumerator::new()?.get_default_device(direction(source)).and_then(|d| d.get_id()).ok();
            if stream.as_ref().is_some_and(|s| now.as_ref().is_some_and(|n| *n != s.id)) {
                stream = None;
            }
        }
        if stream.is_none() && Instant::now() >= retry_at {
            match Stream::open(source, device.as_deref()) {
                Ok(s) => {
                    stream = Some(s);
                    status(None);
                }
                Err(e) => {
                    status(Some(format!("音声デバイスを開けません({e})。再接続を待っています。")));
                    retry_at = Instant::now() + Duration::from_secs(1);
                }
            }
        }
        if let Some(s) = &stream {
            let r = (|| {
                while s.capture.get_next_packet_size()?.unwrap_or(0) > 0 {
                    s.capture.read_from_device_to_deque(&mut bytes)?;
                }
                Ok::<_, wasapi::WasapiError>(())
            })();
            if r.is_err() {
                status(Some("音声デバイスが切断されました。再接続しています。".into()));
                stream = None;
            }
        }
        samples.clear();
        let whole = bytes.len() / 4 * 4;
        let raw: Vec<u8> = bytes.drain(..whole).collect();
        samples.extend(raw.as_chunks::<4>().0.iter().map(|b| {
            // 壊れた値が1つでも混ざると、以後の音声検出が働かなくなる。
            let v = f32::from_le_bytes(*b);
            if v.is_finite() { v } else { 0.0 }
        }));
        let peak = samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        ctl.set_level(source, peak.max(ctl.level(source) * 0.8));
        if ctl.paused.load(Relaxed) {
            samples.fill(0.0);
        }
        let expected = (origin.elapsed().as_secs_f64() * RATE as f64) as u64;
        let missing = expected.saturating_sub(produced + samples.len() as u64);
        if missing > RATE as u64 / 4 {
            // 不足分は今届いた音より前の時間なので、先に無音を渡す。
            let fill = missing - RATE as u64 / 20;
            let (silent, gap) = split_gap(fill);
            sink(Sound::Samples(&vec![0.0; silent as usize]));
            if gap > 0 {
                sink(Sound::Gap(gap));
            }
            produced += fill;
        }
        if !samples.is_empty() {
            sink(Sound::Samples(&samples));
            produced += samples.len() as u64;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// 足りない時間を、無音として渡す分と、時刻だけ進める分に分ける。
/// 長い途切れでも1秒は無音を渡し、話の途中だった発言を終わらせる。
fn split_gap(fill: u64) -> (u64, u64) {
    if fill > LONG_GAP { (RATE as u64, fill - RATE as u64) } else { (fill, 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_of_sleep_do_not_become_hours_of_silence() {
        let (hour, sec) = (RATE as u64 * 3600, RATE as u64);
        assert_eq!(split_gap(sec * 2), (sec * 2, 0));
        assert_eq!(split_gap(hour * 8), (sec, hour * 8 - sec));
    }
}
