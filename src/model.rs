//! 会議データの型。画面・保存・Claude連携・議事録のすべてがこの型を共有する。
use chrono::{DateTime, Local};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 音の入り口。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Source {
    Mic,
    Pc,
}

/// 話者ID。0 は「自分」(オンライン会議のマイク)、1以降は声の特徴で分けた参加者。
pub type SpeakerId = u32;
pub const SELF_SPEAKER: SpeakerId = 0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Utterance {
    pub id: u64,
    pub source: Source,
    pub speaker: SpeakerId,
    /// 会議開始からのミリ秒。
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeakerName {
    pub name: String,
    /// 利用者が自分で入力した名前。Claudeの推定より常に優先する。
    pub manual: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TopicStatus {
    #[default]
    NotStarted,
    InProgress,
    Done,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Topic {
    pub id: String,
    pub title: String,
    pub status: TopicStatus,
    /// 1文の要点。
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Decision {
    pub id: String,
    pub text: String,
    /// 根拠になった発言番号。
    pub evidence: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Question {
    pub id: String,
    pub text: String,
    pub resolved: bool,
    pub evidence: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Action {
    pub id: String,
    pub task: String,
    /// 担当者。会話で示されていなければ空文字。
    pub assignee: String,
    /// 期限。会話で示されていなければ空文字。
    pub due: String,
    pub done: bool,
    pub evidence: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuessedName {
    pub speaker: u32,
    pub name: String,
}

/// Claudeが返す会議の整理結果。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Analysis {
    pub title: String,
    /// いま参加者が次にすべきこと。1文。
    pub next_action: String,
    /// 会話の流れ。
    pub flow: String,
    /// 会議全体の要約。
    pub summary: String,
    pub topics: Vec<Topic>,
    pub decisions: Vec<Decision>,
    pub questions: Vec<Question>,
    pub actions: Vec<Action>,
    pub speaker_names: Vec<GuessedName>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meeting {
    pub started_at: DateTime<Local>,
    pub ended_at: Option<DateTime<Local>>,
    pub utterances: Vec<Utterance>,
    pub names: BTreeMap<SpeakerId, SpeakerName>,
    pub analysis: Analysis,
    /// 利用者が編集・完了した項目のID。Claudeの更新で上書きしない。
    pub locked: std::collections::BTreeSet<String>,
    /// 利用者が削除した項目(IDと内容)。Claudeが再び返しても復活させない。
    pub removed: BTreeMap<String, String>,
}

impl Meeting {
    pub fn new() -> Self {
        Self {
            started_at: Local::now(),
            ended_at: None,
            utterances: vec![],
            names: BTreeMap::new(),
            analysis: Analysis::default(),
            locked: Default::default(),
            removed: Default::default(),
        }
    }

    /// 画面や議事録に出す話者名。推定した名前には「(推定)」を付ける。
    pub fn speaker_label(&self, id: SpeakerId) -> String {
        match self.names.get(&id) {
            Some(n) if !n.name.is_empty() && n.manual => n.name.clone(),
            Some(n) if !n.name.is_empty() => format!("{}(推定)", n.name),
            _ => default_label(id),
        }
    }

    pub fn speakers(&self) -> Vec<SpeakerId> {
        let mut v: Vec<_> = self.utterances.iter().map(|u| u.speaker).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// 発言を開始時刻順の位置に入れる。2つの音源は認識の完了順が前後するため。
    pub fn insert(&mut self, u: Utterance) {
        let at = self.utterances.partition_point(|x| (x.start_ms, x.id) <= (u.start_ms, u.id));
        self.utterances.insert(at, u);
    }

    /// 話者 `from` を `to` にまとめる。
    pub fn merge_speaker(&mut self, from: SpeakerId, to: SpeakerId) {
        for u in &mut self.utterances {
            if u.speaker == from {
                u.speaker = to;
            }
        }
        // 名前が片方にしかなければ引き継ぐ。利用者が入力した名前は推定より優先する。
        if let Some(f) = self.names.remove(&from) {
            let t = self.names.entry(to).or_default();
            if !f.name.is_empty() && (t.name.is_empty() || (f.manual && !t.manual)) {
                *t = f;
            }
        }
    }

    /// Claudeの新しい結果を取り込む。利用者が触った項目は利用者の内容を残す。
    pub fn apply_analysis(&mut self, mut new: Analysis) {
        let (locked, removed) = (&self.locked, &self.removed);
        keep(&mut new.topics, &self.analysis.topics, |x| &x.id, locked, removed);
        keep(&mut new.decisions, &self.analysis.decisions, |x| &x.id, locked, removed);
        keep(&mut new.questions, &self.analysis.questions, |x| &x.id, locked, removed);
        keep(&mut new.actions, &self.analysis.actions, |x| &x.id, locked, removed);
        if locked.contains("title") {
            new.title = self.analysis.title.clone();
        }
        if locked.contains("summary") {
            new.summary = self.analysis.summary.clone();
        }
        let known = self.speakers();
        for g in &new.speaker_names {
            let name = g.name.trim();
            if name.is_empty() || !known.contains(&g.speaker) {
                continue;
            }
            let e = self.names.entry(g.speaker).or_default();
            if !e.manual {
                e.name = name.chars().take(40).collect();
            }
        }
        self.analysis = new;
    }

    pub fn duration_ms(&self) -> u64 {
        self.utterances.iter().map(|u| u.end_ms).max().unwrap_or(0)
    }
}

impl Default for Meeting {
    fn default() -> Self {
        Self::new()
    }
}

fn keep<T: Clone>(
    new: &mut Vec<T>,
    old: &[T],
    id: impl Fn(&T) -> &String,
    locked: &std::collections::BTreeSet<String>,
    removed: &BTreeMap<String, String>,
) {
    new.retain(|x| !removed.contains_key(id(x)));
    let mut seen = std::collections::BTreeSet::new();
    new.retain(|x| seen.insert(id(x).clone()));
    for o in old.iter().filter(|o| locked.contains(id(o))) {
        match new.iter_mut().find(|n| id(n) == id(o)) {
            Some(n) => *n = o.clone(),
            None => new.push(o.clone()),
        }
    }
}

/// 1→参加者A、26→参加者Z、27→参加者AA。
pub fn default_label(id: SpeakerId) -> String {
    if id == SELF_SPEAKER {
        return "自分".into();
    }
    let mut n = id;
    let mut s = vec![];
    while n > 0 {
        n -= 1;
        s.push((b'A' + (n % 26) as u8) as char);
        n /= 26;
    }
    format!("参加者{}", s.iter().rev().collect::<String>())
}

pub fn clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utt(id: u64, speaker: u32, start_ms: u64) -> Utterance {
        Utterance { id, source: Source::Pc, speaker, start_ms, end_ms: start_ms + 500, text: "x".into() }
    }
    fn action(id: &str, task: &str) -> Action {
        Action { id: id.into(), task: task.into(), ..Default::default() }
    }

    #[test]
    fn labels() {
        assert_eq!(default_label(0), "自分");
        assert_eq!(default_label(1), "参加者A");
        assert_eq!(default_label(26), "参加者Z");
        assert_eq!(default_label(27), "参加者AA");
        assert_eq!(clock(3_723_000), "01:02:03");
    }

    #[test]
    fn utterances_are_sorted_by_time() {
        let mut m = Meeting::new();
        m.insert(utt(1, 1, 5000));
        m.insert(utt(2, 2, 1000));
        m.insert(utt(3, 1, 5000));
        assert_eq!(m.utterances.iter().map(|u| u.id).collect::<Vec<_>>(), [2, 1, 3]);
    }

    #[test]
    fn user_edits_survive_analysis() {
        let mut m = Meeting::new();
        m.insert(utt(1, 1, 0));
        m.analysis.actions = vec![action("a1", "利用者が直した内容"), action("a2", "消す"), action("a3", "旧")];
        m.locked.insert("a1".into());
        m.removed.insert("a2".into(), "消す".into());
        m.names.insert(1, SpeakerName { name: "佐藤".into(), manual: true });
        m.apply_analysis(Analysis {
            actions: vec![action("a2", "消す"), action("a3", "新"), action("a3", "重複")],
            speaker_names: vec![GuessedName { speaker: 1, name: "田中".into() }, GuessedName { speaker: 9, name: "幻".into() }],
            ..Default::default()
        });
        let t: Vec<_> = m.analysis.actions.iter().map(|a| a.task.as_str()).collect();
        assert_eq!(t, ["新", "利用者が直した内容"]);
        assert_eq!(m.speaker_label(1), "佐藤");
        assert!(!m.names.contains_key(&9));
    }

    #[test]
    fn merging_keeps_the_entered_name() {
        let name = |n: &str, manual| SpeakerName { name: n.into(), manual };
        let mut m = Meeting::new();
        m.insert(utt(1, 1, 0));
        m.insert(utt(2, 2, 1000));
        m.names.insert(2, name("佐藤", true));
        m.names.insert(1, name("田中", false));
        m.merge_speaker(2, 1);
        assert_eq!(m.speaker_label(1), "佐藤");
        m.names.insert(4, name("", true));
        m.merge_speaker(4, 1);
        assert_eq!(m.speaker_label(1), "佐藤");
        m.names.insert(3, name("鈴木", false));
        m.merge_speaker(3, 1);
        assert_eq!(m.speaker_label(1), "佐藤");
    }

    #[test]
    fn guessed_name_is_marked() {
        let mut m = Meeting::new();
        m.insert(utt(1, 1, 0));
        m.apply_analysis(Analysis { speaker_names: vec![GuessedName { speaker: 1, name: "田中".into() }], ..Default::default() });
        assert_eq!(m.speaker_label(1), "田中(推定)");
    }
}
