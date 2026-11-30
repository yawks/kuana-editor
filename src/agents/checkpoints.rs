//! What a session's agent changed, turn by turn, so its files can go back to
//! how they were before any of the user's messages (or before the session):
//! Before/after snapshots let a reverse three-way merge preserve independent
//! edits instead of replacing entire files.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// A file before an agent wrote it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Before {
    /// It didn't exist.
    Missing,
    /// Its open document's text (unsaved edits included), put back through
    /// the document.
    Text(String),
    /// Its bytes on disk (no open document), put back as they were, in
    /// whatever encoding.
    Bytes(#[serde(with = "base64_bytes")] Arc<[u8]>),
}

/// Bytes in a saved session as base64 text.
mod base64_bytes {
    use base64::Engine as _;
    use std::sync::Arc;

    pub fn serialize<S: serde::Serializer>(bytes: &Arc<[u8]>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Arc<[u8]>, D::Error> {
        let text: String = serde::Deserialize::deserialize(deserializer)?;
        base64::engine::general_purpose::STANDARD.decode(text).map(Into::into).map_err(serde::de::Error::custom)
    }
}

impl Before {
    /// Its text as the editor would show it; None when it didn't exist.
    pub fn text(&self) -> Option<String> {
        match self {
            Before::Missing => None,
            Before::Text(text) => Some(text.clone()),
            Before::Bytes(bytes) => Some(crate::encoding::decode(bytes, None).0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Write {
    pub turn: usize,
    pub path: PathBuf,
    pub before: Before,
    /// The agent's result. Old sessions without it cannot be safely reverted.
    #[serde(default)]
    pub after: Option<Before>,
}

/// Kept with the session (`history::Saved`), so its files can still go
/// back after Kuana restarts.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Checkpoints {
    writes: Vec<Write>,
}

impl Checkpoints {
    /// Starts a write snapshot. Repeated announcements of a pending write
    /// keep its original state; completed writes remain separate.
    pub fn note(&mut self, turn: usize, path: &Path, before: Before) {
        if !self.writes.iter().rev().find(|w| w.turn == turn && w.path == path).is_some_and(|w| w.after.is_none()) {
            self.writes.push(Write { turn, path: path.to_path_buf(), before, after: None });
        }
    }

    /// Whether `path`'s state before `turn` is kept.
    pub fn has(&self, turn: usize, path: &Path) -> bool {
        self.writes.iter().any(|w| w.turn == turn && w.path == path)
    }

    /// Whether anything was written in `turn` or after.
    pub fn changed_since(&self, turn: usize) -> bool {
        self.writes.iter().any(|w| w.turn >= turn)
    }

    pub fn missing_results_since(&self, turn: usize) -> bool {
        self.writes.iter().any(|w| w.turn >= turn && w.after.is_none())
    }

    pub fn finish(&mut self, turn: usize, path: &Path, after: Before) {
        if let Some(write) = self.writes.iter_mut().rev().find(|w| w.turn == turn && w.path == path) {
            write.after = Some(after);
        }
    }

    pub fn pending(&self, turn: usize) -> Vec<PathBuf> {
        self.writes.iter().filter(|w| w.turn == turn && w.after.is_none()).map(|w| w.path.clone()).collect()
    }

    pub fn drop_unchanged(&mut self, turn: usize) {
        self.writes.retain(|w| w.turn != turn || !w.after.as_ref().is_some_and(|after| same(&w.before, after)));
    }

    /// Reverse each turn separately, keeping edits made between turns too.
    /// Nothing is written if a snapshot is missing or a merge conflicts.
    pub fn revert(&self, turn: usize, path: &Path, mut current: Before) -> Result<Before, String> {
        let mut writes: Vec<_> = self.writes.iter().filter(|w| w.turn >= turn && w.path == path).collect();
        writes.sort_by_key(|w| w.turn);
        for write in writes.into_iter().rev() {
            let after = write.after.as_ref().ok_or("No agent result recorded; safe revert is unavailable for this change")?;
            current = reverse(&write.before, after, &current)?;
        }
        Ok(current)
    }

    pub fn forget_path_from(&mut self, turn: usize, path: &Path) {
        self.writes.retain(|w| w.turn < turn || w.path != path);
    }

    /// The files to put back for the state before `turn`: each file written
    /// in it or later, with its text before the first of those writes.
    pub fn restore_to(&self, turn: usize) -> Vec<(PathBuf, Before)> {
        let mut files: Vec<(PathBuf, Before)> = Vec::new();
        let mut later: Vec<&Write> = self.writes.iter().filter(|w| w.turn >= turn).collect();
        later.sort_by_key(|w| w.turn);
        for write in later {
            if !files.iter().any(|(path, _)| *path == write.path) {
                files.push((write.path.clone(), write.before.clone()));
            }
        }
        files
    }

    /// Every file the session changed, with what it was before the session.
    pub fn files(&self) -> Vec<(PathBuf, Before)> {
        self.restore_to(0)
    }

    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }

    /// The files noted in `turn`, with what they were before it.
    pub fn of_turn(&self, turn: usize) -> Vec<(PathBuf, Before)> {
        self.writes.iter().filter(|w| w.turn == turn).map(|w| (w.path.clone(), w.before.clone())).collect()
    }

    /// Forgets `path`'s note in `turn` (it ended the turn as it began it: a
    /// change refused, or undone).
    pub fn forget(&mut self, turn: usize, path: &Path) {
        self.writes.retain(|w| !(w.turn == turn && w.path == path));
    }

    /// Forgets the writes of `turn` and after (they were undone).
    pub fn forget_from(&mut self, turn: usize) {
        self.writes.retain(|w| w.turn < turn);
    }

    /// The turns from `turn` on are forgotten but their files stay as the
    /// agent left them: their write snapshots count as the turn before's.
    pub fn fold_from(&mut self, turn: usize) {
        let into = turn.saturating_sub(1);
        let (mut kept, mut later): (Vec<Write>, Vec<Write>) = std::mem::take(&mut self.writes).into_iter().partition(|w| w.turn < turn);
        later.sort_by_key(|w| w.turn);
        for write in later {
            // Keep the individual before/after pairs, not a whole-file diff
            // that would also include manual edits between turns.
            kept.push(Write { turn: into, ..write });
        }
        self.writes = kept;
    }

    pub fn clear(&mut self) {
        self.writes.clear();
    }
}

fn same(a: &Before, b: &Before) -> bool {
    match (a, b) {
        (Before::Missing, Before::Missing) => true,
        (Before::Missing, _) | (_, Before::Missing) => false,
        (Before::Bytes(a), Before::Bytes(b)) => a == b,
        (Before::Text(a), Before::Text(b)) => a == b,
        (Before::Text(text), Before::Bytes(bytes)) | (Before::Bytes(bytes), Before::Text(text)) => text.as_bytes() == bytes.as_ref(),
    }
}

fn reverse(before: &Before, after: &Before, current: &Before) -> Result<Before, String> {
    if same(before, current) {
        return Ok(current.clone());
    }
    if same(after, current) {
        return Ok(before.clone());
    }
    // Never delete a new file subsequently edited, resurrect a manually
    // deleted file, or decode binary/non-UTF-8 bytes to perform a lossy merge.
    let text = |state: &Before| match state {
        Before::Text(text) => Some(text.clone()),
        Before::Bytes(bytes) if !crate::encoding::looks_binary(bytes) => std::str::from_utf8(bytes).ok().map(str::to_owned),
        _ => None,
    };
    if let (Some(base), Some(ours), Some(theirs)) = (text(after), text(current), text(before))
        && let Some(merged) = crate::conflict::merge3(&base, &ours, &theirs)
    {
        return Ok(match current {
            Before::Text(_) => Before::Text(merged),
            _ => Before::Bytes(merged.into_bytes().into()),
        });
    }
    Err("Conflict with later edits; file left unchanged".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Before {
        Before::Text(value.into())
    }

    #[test]
    fn revert_preserves_independent_edits_and_rejects_conflicts() {
        let before = text("let count = 1;\nlet name = \"old\";\n");
        let after = text("let count = 2;\nlet name = \"old\";\n");
        let current = text("let count = 2;\nlet name = \"mine\";\n");
        assert_eq!(reverse(&before, &after, &current).unwrap(), text("let count = 1;\nlet name = \"mine\";\n"));
        assert!(reverse(&before, &after, &text("let count = 3;\nlet name = \"old\";\n")).is_err());
        assert_eq!(reverse(&before, &after, &before).unwrap(), before);
    }

    #[test]
    fn creations_deletions_and_binary_files_are_conservative() {
        let missing = Before::Missing;
        assert_eq!(reverse(&missing, &text("new"), &text("new")).unwrap(), missing);
        assert!(reverse(&missing, &text("new"), &text("my edits")).is_err());
        assert_eq!(reverse(&text("old"), &missing, &missing).unwrap(), text("old"));
        assert!(reverse(&text("old"), &missing, &text("recreated")).is_err());
        assert!(reverse(&text("old"), &text("new"), &missing).is_err());
        let binary = Before::Bytes(Arc::from(&b"\0\xff"[..]));
        assert_eq!(reverse(&missing, &binary, &binary).unwrap(), missing);
        assert!(reverse(&binary, &text("new"), &text("mine")).is_err());
        let encoded = Before::Bytes(Arc::from(&b"caf\xe9"[..]));
        assert!(reverse(&encoded, &text("new"), &text("mine")).is_err());
    }

    #[test]
    fn reverse_turns_separately_preserves_manual_edits_between_them() {
        let path = Path::new("/p/a.rs");
        let mut c = Checkpoints::default();
        c.note(1, path, text("a = 1;\nb = 1;\nc = 1;\n"));
        c.finish(1, path, text("a = 2;\nb = 1;\nc = 1;\n"));
        // The user changed b between turns.
        c.note(2, path, text("a = 2;\nb = 7;\nc = 1;\n"));
        c.finish(2, path, text("a = 2;\nb = 7;\nc = 2;\n"));
        let current = text("a = 2;\nb = 7;\nc = 2;\n");
        let expected = text("a = 1;\nb = 7;\nc = 1;\n");
        assert_eq!(c.revert(1, path, current.clone()).unwrap(), expected);
        // Keep Files and Send must not squash away the user's b edit.
        c.fold_from(2);
        assert_eq!(c.revert(0, path, current).unwrap(), expected);
        let saved = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Checkpoints>(&saved).unwrap(), c);
    }

    #[test]
    fn completed_writes_in_one_turn_keep_their_own_snapshots() {
        let path = Path::new("/p/a.rs");
        let mut c = Checkpoints::default();
        c.note(1, path, text("a = 1;\nb = 1;\nc = 1;\n"));
        c.finish(1, path, text("a = 2;\nb = 1;\nc = 1;\n"));
        c.note(1, path, text("a = 2;\nb = 7;\nc = 1;\n"));
        c.finish(1, path, text("a = 2;\nb = 7;\nc = 2;\n"));
        assert_eq!(c.revert(1, path, text("a = 2;\nb = 7;\nc = 2;\n")).unwrap(), text("a = 1;\nb = 7;\nc = 1;\n"));
        c.drop_unchanged(1);
        assert!(c.changed_since(1));
        let other = Path::new("/p/unchanged");
        c.note(1, other, text("unchanged"));
        c.finish(1, other, text("unchanged"));
        c.drop_unchanged(1);
        assert!(!c.has(1, other));
    }

    #[test]
    fn utf8_bytes_keep_crlf_and_no_final_newline_when_merged() {
        let bytes = |s: &str| Before::Bytes(Arc::from(s.as_bytes()));
        assert_eq!(
            reverse(&bytes("a = 1;\r\nb = 1;"), &bytes("a = 2;\r\nb = 1;"), &bytes("a = 2;\r\nb = 7;")).unwrap(),
            bytes("a = 1;\r\nb = 7;")
        );
    }

    #[test]
    fn legacy_checkpoints_fail_closed_and_failed_paths_remain_retryable() {
        let path = Path::new("/p/a");
        let mut c = Checkpoints::default();
        c.note(1, path, text("old"));
        assert!(c.missing_results_since(1));
        assert!(!c.missing_results_since(2));
        let saved = serde_json::to_value(&c).unwrap();
        assert!(c.revert(1, path, text("new")).is_err());
        let mut legacy = saved;
        legacy[0].as_object_mut().unwrap().remove("after");
        let restored: Checkpoints = serde_json::from_value(legacy).unwrap();
        assert!(restored.revert(1, path, text("new")).is_err());
        c.finish(1, path, text("new"));
        assert!(!c.missing_results_since(1));
        c.note(1, Path::new("/p/b"), text("b"));
        c.forget_path_from(1, Path::new("/p/b"));
        assert!(c.changed_since(1));
        assert_eq!(c.revert(1, path, text("new")).unwrap(), text("old"));
        c.forget_path_from(1, path);
        assert!(!c.changed_since(1));
    }

    #[test]
    fn files_go_back_to_before_a_turn() {
        let mut c = Checkpoints::default();
        let (a, b) = (Path::new("/p/a.rs"), Path::new("/p/b.rs"));
        let text = |t: &str| Before::Text(t.into());
        c.note(1, a, text("a0"));
        c.note(1, a, text("a1")); // a second write in turn 1: still a0
        c.note(2, a, text("a2"));
        c.note(2, b, Before::Missing); // created in turn 2
        c.note(3, a, text("a3"));
        assert_eq!(c.restore_to(1), vec![(a.to_path_buf(), text("a0")), (b.to_path_buf(), Before::Missing)]);
        assert_eq!(c.files(), c.restore_to(1));
        assert_eq!(c.restore_to(2), vec![(a.to_path_buf(), text("a2")), (b.to_path_buf(), Before::Missing)]);
        assert_eq!(c.restore_to(3), vec![(a.to_path_buf(), text("a3"))]);
        assert!(c.restore_to(4).is_empty() && !c.changed_since(4));
        // Saved with the session and read back the same.
        let mut bytes = Checkpoints::default();
        bytes.note(1, a, Before::Bytes(vec![0, 255, 10].into()));
        let json = serde_json::to_string(&bytes).unwrap();
        assert_eq!(serde_json::from_str::<Checkpoints>(&json).unwrap().files(), bytes.files());
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Checkpoints>(&json).unwrap().files(), c.files());
        assert_eq!(c.of_turn(2), vec![(a.to_path_buf(), text("a2")), (b.to_path_buf(), Before::Missing)]);
        c.forget(2, b);
        assert_eq!(c.of_turn(2), vec![(a.to_path_buf(), text("a2"))]);
        c.forget_from(2);
        assert_eq!(c.restore_to(1), vec![(a.to_path_buf(), text("a0"))]);
        c.clear();
        assert!(!c.changed_since(0) && c.is_empty());
        // Turns forgotten with their files kept: their writes join the turn
        // before, which keeps its own earlier one.
        let mut c = Checkpoints::default();
        c.note(1, a, text("a0"));
        c.note(2, a, text("a1"));
        c.note(2, b, Before::Missing);
        c.note(3, b, text("b1"));
        c.fold_from(2);
        assert_eq!(c.restore_to(1), vec![(a.to_path_buf(), text("a0")), (b.to_path_buf(), Before::Missing)]);
        assert!(!c.changed_since(2));
        // Bytes read back as the editor would decode them.
        assert_eq!(Before::Bytes(Arc::from(&b"caf\xe9"[..])).text().as_deref(), Some("café"));
    }
}
