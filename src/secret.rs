//! Claude APIキーの保管。Windows資格情報マネージャーだけに保存し、ファイルやログには書かない。
use anyhow::{Result, bail};
use zeroize::Zeroizing;

fn entry() -> Result<keyring::v1::Entry> {
    Ok(keyring::v1::Entry::new("re-otomoji", "anthropic-api-key")?)
}

pub fn load() -> Option<Zeroizing<String>> {
    entry().ok()?.get_password().ok().map(Zeroizing::new)
}

pub fn save(key: &str) -> Result<()> {
    let key = key.trim();
    if !key.starts_with("sk-ant-") || key.len() < 20 || !key.chars().all(|c| c.is_ascii_graphic()) {
        bail!("APIキーの形式が正しくありません(sk-ant- で始まるキーを入力してください)");
    }
    Ok(entry()?.set_password(key)?)
}

pub fn delete() -> Result<()> {
    Ok(entry()?.delete_credential()?)
}
