//! 議事録のHTML。1ファイルで完結し、スクリプトも外部読み込みも含まない。
use crate::model::{Meeting, TopicStatus, clock};
use anyhow::Result;
use std::{
    fmt::Write as _,
    io::Write as _,
    path::{Path, PathBuf},
};

const CSS: &str = include_str!("minutes.css");

/// 会話やClaudeの出力はすべてこの関数を通す。HTMLとして解釈される文字を残さない。
fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

fn or_undecided(s: &str) -> String {
    if s.trim().is_empty() { "<span class=\"tbd\">未定</span>".into() } else { esc(s) }
}

pub fn title(m: &Meeting) -> String {
    let t = m.analysis.title.trim();
    if t.is_empty() { format!("{} の会議", m.started_at.format("%Y年%m月%d日")) } else { t.into() }
}

pub fn render(m: &Meeting) -> String {
    // 「追加」を押したまま書かれなかった空の項目は載せない。
    let mut a = m.analysis.clone();
    a.actions.retain(|x| !x.task.trim().is_empty());
    a.decisions.retain(|x| !x.text.trim().is_empty());
    a.questions.retain(|x| !x.text.trim().is_empty());
    let mut h = String::new();
    let t = esc(&title(m));
    // 根拠の発言へのリンク。存在しない番号は出さない。
    let refs = |ids: &[u64]| -> String {
        ids.iter()
            .filter_map(|id| m.utterances.iter().find(|u| u.id == *id))
            .map(|u| format!(" <a class=\"ref\" href=\"#u{}\">{}</a>", u.id, clock(u.start_ms)))
            .collect()
    };
    let _ = write!(
        h,
        "<!DOCTYPE html>\n<html lang=\"ja\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{t}</title><style>{CSS}</style></head><body><main>\
         <header><h1>{t}</h1><dl>"
    );
    let end = m.ended_at.map(|e| e.format("〜%H:%M").to_string()).unwrap_or_default();
    let who: Vec<_> = m.speakers().iter().map(|s| esc(&m.speaker_label(*s))).collect();
    let _ = write!(
        h,
        "<div><dt>日時</dt><dd>{}{end}</dd></div><div><dt>参加者</dt><dd>{}</dd></div></dl></header>",
        m.started_at.format("%Y年%m月%d日 %H:%M"),
        who.join("、")
    );
    if !a.summary.trim().is_empty() {
        let _ = write!(h, "<section><h2>要約</h2><p>{}</p></section>", esc(&a.summary).replace('\n', "<br>"));
    }
    h.push_str("<section><h2>ネクストアクション</h2>");
    if a.actions.is_empty() {
        h.push_str("<p class=\"none\">なし</p>");
    } else {
        h.push_str("<table><thead><tr><th>内容</th><th>担当</th><th>期限</th><th>状態</th></tr></thead><tbody>");
        for x in &a.actions {
            let _ = write!(
                h,
                "<tr><td>{}{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(&x.task),
                refs(&x.evidence),
                or_undecided(&x.assignee),
                or_undecided(&x.due),
                if x.done { "完了" } else { "未完了" }
            );
        }
        h.push_str("</tbody></table>");
    }
    h.push_str("</section><section><h2>決定事項</h2>");
    list(&mut h, a.decisions.iter().map(|d| format!("{}{}", esc(&d.text), refs(&d.evidence))));
    h.push_str("</section><section><h2>不明点・確認事項</h2>");
    list(
        &mut h,
        a.questions.iter().map(|q| {
            format!("{}{}{}", esc(&q.text), if q.resolved { " <span class=\"ok\">解決済み</span>" } else { "" }, refs(&q.evidence))
        }),
    );
    h.push_str("</section>");
    if !a.topics.is_empty() {
        h.push_str("<section><h2>議題</h2>");
        for x in &a.topics {
            let st = match x.status {
                TopicStatus::NotStarted => "未着手",
                TopicStatus::InProgress => "継続",
                TopicStatus::Done => "完了",
            };
            let _ = write!(h, "<h3>{} <small>{st}</small></h3><p>{}</p>", esc(&x.title), esc(&x.summary));
        }
        h.push_str("</section>");
    }
    h.push_str("<section><h2>発言の全文</h2><div class=\"log\">");
    for u in &m.utterances {
        let _ = write!(
            h,
            "<div class=\"u\" id=\"u{}\"><time>{}</time><b>{}</b><p>{}</p></div>",
            u.id,
            clock(u.start_ms),
            esc(&m.speaker_label(u.speaker)),
            esc(&u.text)
        );
    }
    h.push_str("</div></section><footer>音声認識とAIによる自動作成です。「(推定)」の名前を含め、内容に誤りがないか確認してください。</footer></main></body></html>\n");
    h
}

fn list(h: &mut String, items: impl Iterator<Item = String>) {
    let s: String = items.map(|i| format!("<li>{i}</li>")).collect();
    h.push_str(&if s.is_empty() { "<p class=\"none\">なし</p>".into() } else { format!("<ul>{s}</ul>") });
}

/// 会議名をファイル名に使える形にする。フォルダの区切りやWindowsの禁止文字は取り除く。
fn file_stem(m: &Meeting) -> String {
    let t: String = title(m)
        .chars()
        .map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .take(50)
        .collect();
    format!("{}_{}", m.started_at.format("%Y%m%d_%H%M"), t.trim().trim_end_matches('.'))
}

/// 議事録を保存する。同名のファイルは上書きせず、番号を付ける。
pub fn save(m: &Meeting, dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stem = file_stem(m);
    for n in 1.. {
        let p = dir.join(if n == 1 { format!("{stem}.html") } else { format!("{stem}_{n}.html") });
        match std::fs::File::create_new(&p) {
            Ok(mut f) => {
                f.write_all(render(m).as_bytes())?;
                f.sync_all()?;
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn hostile() -> Meeting {
        let x = "<script>alert(1)</script>\"'&";
        let mut m = Meeting::new();
        m.insert(Utterance { id: 1, source: Source::Pc, speaker: 1, start_ms: 61_000, end_ms: 62_000, text: x.into() });
        m.names.insert(1, SpeakerName { name: x.into(), manual: true });
        m.analysis = Analysis {
            title: format!("..\\..\\{x}"),
            summary: x.into(),
            topics: vec![Topic { title: x.into(), summary: x.into(), ..Default::default() }],
            decisions: vec![Decision { text: x.into(), evidence: vec![1, 999], ..Default::default() }],
            questions: vec![Question { text: x.into(), ..Default::default() }],
            actions: vec![Action { task: x.into(), assignee: x.into(), ..Default::default() }],
            ..Default::default()
        };
        m
    }

    #[test]
    fn everything_is_escaped() {
        let h = render(&hostile());
        assert!(!h.contains("<script"));
        assert!(h.contains("&lt;script&gt;"));
        assert!(h.contains("default-src 'none'"));
        assert!(h.contains("href=\"#u1\">00:01:01"));
        assert!(!h.contains("#u999"));
        assert!(h.contains("未定"));
    }

    #[test]
    fn blank_items_are_left_out() {
        let mut m = Meeting::new();
        m.analysis.actions.push(Action { id: "a-user-1".into(), task: " ".into(), ..Default::default() });
        m.analysis.decisions.push(Decision::default());
        let h = render(&m);
        assert!(!h.contains("<table>") && !h.contains("<li>"));
    }

    #[test]
    fn saves_inside_dir_without_overwriting() {
        let d = std::env::temp_dir().join(format!("re-otomoji-min-{}", std::process::id()));
        let (a, b) = (save(&hostile(), &d).unwrap(), save(&hostile(), &d).unwrap());
        assert_ne!(a, b);
        assert_eq!(a.parent().unwrap(), d);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
