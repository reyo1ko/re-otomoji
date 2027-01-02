//! 設定と、異常終了に備えた会議データの自動保存。
//!
//! 自動保存はWindowsのDPAPIで暗号化する。同じWindowsユーザーでなければ復号できない。
use crate::model::Meeting;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// Zoom / Teams など。マイク=自分、PC音声=相手。
    Online,
    /// 1本のマイクで全員の声を録る。
    InPerson,
}

/// 画面の色。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub mode: Mode,
    /// None は「Windowsの既定のデバイス」。
    pub mic: Option<String>,
    pub pc: Option<String>,
    pub split_mic: bool,
    pub max_speakers: usize,
    /// 文字起こしテキストをClaudeへ送ることへの同意。既定では送らない。
    pub claude: bool,
    pub claude_model: String,
    pub interval_secs: u64,
    pub always_on_top: bool,
    pub output_dir: PathBuf,
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        Self {
            theme: Theme::Light,
            mode: Mode::Online,
            mic: None,
            pc: None,
            split_mic: false,
            max_speakers: 0,
            claude: false,
            claude_model: crate::claude::MODELS[0].0.into(),
            interval_secs: 30,
            always_on_top: false,
            output_dir: home.join("Documents").join("re-otomoji"),
        }
    }
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open() -> Result<Self> {
        let dir = match std::env::var_os("RE_OTOMOJI_DATA") {
            Some(d) => PathBuf::from(d),
            None => match std::env::var_os("LOCALAPPDATA") {
                Some(d) => PathBuf::from(d).join("re-otomoji"),
                None => bail!("LOCALAPPDATA が設定されていません"),
            },
        };
        Self::at(dir)
    }

    pub fn at(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn settings(&self) -> Settings {
        let mut s: Settings = std::fs::read(self.dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // 設定ファイルが書き換えられていても、想定外のモデル名や間隔は使わない。
        if !crate::claude::MODELS.iter().any(|m| m.0 == s.claude_model) {
            s.claude_model = Settings::default().claude_model;
        }
        s.interval_secs = s.interval_secs.clamp(15, 600);
        s
    }

    pub fn save_settings(&self, s: &Settings) -> Result<()> {
        write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec_pretty(s)?)
    }

    /// 会議ごとに別のファイルへ保存する。未保存の会議を残したまま次の会議を始めても、上書きしない。
    fn recovery(&self, m: &Meeting) -> PathBuf {
        self.dir.join(format!("meeting-{}.recovery", m.started_at.timestamp_millis()))
    }

    pub fn save_recovery(&self, m: &Meeting) -> Result<()> {
        write_atomic(&self.recovery(m), &dpapi::protect(&serde_json::to_vec(m)?)?)
    }

    /// 保存されずに残っている会議。古い順。
    pub fn load_recoveries(&self) -> Vec<Meeting> {
        let read = |p: &Path| -> Option<Meeting> { serde_json::from_slice(&dpapi::unprotect(&std::fs::read(p).ok()?).ok()?).ok() };
        let mut v = vec![];
        for p in std::fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if p.extension().is_none_or(|e| e != "recovery") {
                continue;
            }
            let Some(m) = read(&p) else { continue };
            // 最初の版の meeting.recovery は、会議ごとの名前に直す。
            let want = self.recovery(&m);
            if p != want {
                let _ = std::fs::rename(&p, &want);
            }
            if !m.utterances.is_empty() {
                v.push(m);
            }
        }
        v.sort_by_key(|m| m.started_at);
        v
    }

    pub fn clear_recovery(&self, m: &Meeting) -> Result<()> {
        match std::fs::remove_file(self.recovery(m)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

/// 書き込み途中で落ちても元のファイルが壊れないよう、別名で書いてから置き換える。
fn write_atomic(p: &Path, data: &[u8]) -> Result<()> {
    let tmp = p.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    std::io::Write::write_all(&mut f, data)?;
    f.sync_all()?;
    drop(f);
    Ok(std::fs::rename(&tmp, p)?)
}

mod dpapi {
    use anyhow::{Result, bail};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData},
    };

    pub fn protect(d: &[u8]) -> Result<Vec<u8>> {
        run(d, true)
    }
    pub fn unprotect(d: &[u8]) -> Result<Vec<u8>> {
        run(d, false)
    }

    fn run(d: &[u8], enc: bool) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(d.len())?, pbData: d.as_ptr().cast_mut() };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let n = std::ptr::null();
        // SAFETY: input は呼び出し中有効で、APIは入力を書き換えない。
        // 成功時の out はAPIが確保した領域なので、写してから LocalFree で解放する。
        unsafe {
            let ok = if enc {
                CryptProtectData(&input, n, std::ptr::null(), n.cast(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), n.cast(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            };
            if ok == 0 {
                bail!("会議データの暗号処理に失敗しました");
            }
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData.cast());
            Ok(v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Source, Utterance};

    fn temp(name: &str) -> Store {
        Store::at(std::env::temp_dir().join(format!("re-otomoji-{name}-{}", std::process::id()))).unwrap()
    }

    #[test]
    fn recovery_is_encrypted_and_restores() {
        let s = temp("rec");
        let mut m = Meeting::new();
        assert!(s.load_recoveries().is_empty());
        m.insert(Utterance { id: 1, source: Source::Mic, speaker: 0, start_ms: 0, end_ms: 9, text: "極秘の予算".into() });
        s.save_recovery(&m).unwrap();
        let raw = std::fs::read(s.recovery(&m)).unwrap();
        assert!(!raw.windows(6).any(|w| w == "極秘".as_bytes()));
        assert_eq!(s.load_recoveries(), [m.clone()]);
        // 次の会議を自動保存しても、前の会議は残る。
        let mut next = m.clone();
        next.started_at += chrono::Duration::hours(1);
        s.save_recovery(&next).unwrap();
        assert_eq!(s.load_recoveries(), [m.clone(), next.clone()]);
        s.clear_recovery(&next).unwrap();
        s.clear_recovery(&next).unwrap();
        // 最初の版のファイル名も読める。
        std::fs::rename(s.recovery(&m), s.dir.join("meeting.recovery")).unwrap();
        assert_eq!(s.load_recoveries(), [m.clone()]);
        s.clear_recovery(&m).unwrap();
        assert!(s.load_recoveries().is_empty());
        std::fs::remove_dir_all(&s.dir).unwrap();
    }

    #[test]
    fn broken_or_hostile_settings_fall_back() {
        let s = temp("set");
        std::fs::write(s.dir.join("settings.json"), b"{broken").unwrap();
        assert_eq!(s.settings().theme, Theme::Light);
        assert!(!s.settings().claude, "既定ではClaudeへ送らない");
        std::fs::write(s.dir.join("settings.json"), br#"{"claude_model":"evil","interval_secs":0}"#).unwrap();
        let v = s.settings();
        assert_eq!((v.claude_model.as_str(), v.interval_secs), (crate::claude::MODELS[0].0, 15));
        std::fs::remove_dir_all(&s.dir).unwrap();
    }
}
