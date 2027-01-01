//! 音声モデルの場所と改ざん検査。
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

/// 配布物に含めるモデルとSHA-256。scripts/fetch-models.ps1 の一覧と揃える(テストで照合)。
pub const MANIFEST: [(&str, &str); 10] = [
    ("final/encoder.int8.onnx", "3c9223f05eb8fb24901709c8b56cfe56459fa01f6702c824085ca16fd979e16f"),
    ("final/decoder.int8.onnx", "908f927904f173b887df5c8b856a0111b813371f92971084ec8bc1eaff996dfa"),
    ("final/joiner.int8.onnx", "bbd7583a0cad71cc5314d2076057cf7a36de62f9298f708211d9584a6dbbf196"),
    ("final/tokens.txt", "ec78b13c5d9f156cf0d5fdbd6b5aec5785680f319c92630c11d5d11b14b83a84"),
    ("partial/encoder.int8.onnx", "2c7bd08a8a99f9ddd0d9e458456577b1f6279214e51426f114f9eced44c54e1d"),
    ("partial/decoder.onnx", "58b18211ae06265466bfa17172dab574df94f76c8bcb61a3640c28ba860e4124"),
    ("partial/joiner.int8.onnx", "49cc7ea1d3d35a40a27442db5e89996da64bf0e683a903dce76e99e57a12e4de"),
    ("partial/tokens.txt", "2c3ac659818a48a0c04010e0593bbc4d7c8a24a054340b01131499c05fd52def"),
    ("speaker/campplus.onnx", "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b"),
    ("vad/silero_vad.onnx", "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6"),
];

pub struct Models {
    dir: PathBuf,
}

impl Models {
    /// exeの隣の models を使う。`cargo run` ではプロジェクト直下も探す。
    pub fn locate() -> Result<Self> {
        let exe = std::env::current_exe()?;
        let dir = exe
            .ancestors()
            .skip(1)
            .take(4)
            .map(|p| p.join("models"))
            .find(|p| p.join("final").is_dir())
            .context("音声モデルが見つかりません。exeと同じ場所に models フォルダを置いてください。")?;
        Ok(Self { dir })
    }

    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    /// 全ファイルを照合する。壊れた、または差し替えられたモデルを読み込まないため。
    pub fn verify(&self) -> Result<()> {
        std::thread::scope(|s| {
            let jobs: Vec<_> = MANIFEST.iter().map(|(f, want)| (f, want, s.spawn(move || hash(&self.path(f))))).collect();
            for (f, want, j) in jobs {
                let got = j.join().expect("hash thread").with_context(|| format!("モデル {f} を読めません"))?;
                if got != **want {
                    bail!("モデル {f} の内容が正しくありません。配布元から入れ直してください。");
                }
            }
            Ok(())
        })
    }
}

fn hash(p: &Path) -> Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        match f.read(&mut buf)? {
            0 => break,
            n => h.update(&buf[..n]),
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_tampered_model() {
        let d = std::env::temp_dir().join(format!("re-otomoji-test-{}", std::process::id()));
        for (f, _) in MANIFEST {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"bad").unwrap();
        }
        let e = Models::at(&d).verify().unwrap_err().to_string();
        std::fs::remove_dir_all(&d).unwrap();
        assert!(e.contains("正しくありません"), "{e}");
    }

    #[test]
    fn fetch_script_uses_the_same_hashes() {
        let s = include_str!("../scripts/fetch-models.ps1");
        for (f, h) in MANIFEST {
            assert!(s.lines().any(|l| l.contains(f) && l.contains(h)), "{f}");
        }
    }
}
