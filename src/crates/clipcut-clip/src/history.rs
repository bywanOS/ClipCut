//! Auto Clip history: past jobs, persisted as JSON in the app data dir.
//!
//! One entry per run, newest first, capped so the file stays small. The
//! store is plain functions over a path so tests can drive it with a
//! tempdir and the GUI/API share one format.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::options::ClipOptions;

/// How a job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobStatus {
    /// Still running when last written.
    Running,
    /// Finished, project built.
    Done,
    /// Cancelled by the user.
    Cancelled,
    /// Failed; `message` says why.
    Failed,
}

/// One Auto Clip run, as History shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Unique id (start time based, see [`new_id`]).
    pub id: String,
    /// Unix seconds when the job started.
    pub started_unix: i64,
    /// Source label: the URL or the local file name.
    pub source: String,
    /// Whether the source was a local file.
    pub local: bool,
    /// How it ended.
    pub status: JobStatus,
    /// Clips produced (0 until done).
    pub clips: usize,
    /// Source segment duration, seconds.
    pub duration_seconds: f64,
    /// Built project file, when done.
    pub project_path: Option<String>,
    /// Segment file the job processed, for re-render/open-folder.
    pub segment_path: Option<String>,
    /// Error or note.
    pub message: String,
    /// The options the job ran with, so Render ulang reuses them.
    pub options: ClipOptions,
}

/// Most entries kept.
pub const MAX_ENTRIES: usize = 100;

/// The history file inside an app data dir.
pub fn history_path(data_dir: &Path) -> PathBuf {
    data_dir.join("auto-clip-history.json")
}

/// A fresh entry id from the start time and a process-local counter, so
/// two jobs in the same second still differ.
pub fn new_id(started_unix: i64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{started_unix}-{n}")
}

/// Load history, newest first. A missing or unreadable file is empty
/// history, never an error that blocks the dialog.
pub fn load(path: &Path) -> Vec<HistoryEntry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries: Vec<HistoryEntry> = serde_json::from_str(&text).unwrap_or_default();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.started_unix));
    entries.truncate(MAX_ENTRIES);
    entries
}

/// Save history atomically enough for a settings-style file: write a
/// sibling temp file, then rename over.
pub fn save(path: &Path, entries: &[HistoryEntry]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let mut entries: Vec<HistoryEntry> = entries.to_vec();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.started_unix));
    entries.truncate(MAX_ENTRIES);
    let json = serde_json::to_string_pretty(&entries)
        .map_err(|error| format!("could not encode history: {error}"))?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, json)
        .map_err(|error| format!("could not write {}: {error}", temp.display()))?;
    std::fs::rename(&temp, path)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Insert or replace one entry (matched by id) and save. Returns the
/// full list as stored.
pub fn upsert(path: &Path, entry: HistoryEntry) -> Result<Vec<HistoryEntry>, String> {
    let mut entries = load(path);
    if let Some(existing) = entries.iter_mut().find(|item| item.id == entry.id) {
        *existing = entry;
    } else {
        entries.push(entry);
    }
    save(path, &entries)?;
    Ok(load(path))
}

/// Delete one entry and save. Returns the remaining list.
pub fn delete(path: &Path, id: &str) -> Result<Vec<HistoryEntry>, String> {
    let entries: Vec<HistoryEntry> = load(path)
        .into_iter()
        .filter(|entry| entry.id != id)
        .collect();
    save(path, &entries)?;
    Ok(load(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, started: i64) -> HistoryEntry {
        HistoryEntry {
            id: id.to_owned(),
            started_unix: started,
            source: "https://youtu.be/x".to_owned(),
            local: false,
            status: JobStatus::Done,
            clips: 4,
            duration_seconds: 600.0,
            project_path: Some("/tmp/p/project.concat".to_owned()),
            segment_path: Some("/tmp/segment.mp4".to_owned()),
            message: String::new(),
            options: ClipOptions::default(),
        }
    }

    #[test]
    fn history_round_trips_newest_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = history_path(dir.path());
        assert!(load(&path).is_empty());
        upsert(&path, entry("a", 100)).expect("upsert a");
        upsert(&path, entry("b", 200)).expect("upsert b");
        let mut changed = entry("a", 100);
        changed.clips = 9;
        let entries = upsert(&path, changed).expect("upsert changed");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "b");
        assert_eq!(entries[1].clips, 9);
        let entries = delete(&path, "b").expect("delete");
        assert_eq!(entries.len(), 1);
        assert_eq!(load(&path)[0].id, "a");
    }

    #[test]
    fn corrupt_history_reads_as_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = history_path(dir.path());
        std::fs::write(&path, "not json").expect("write");
        assert!(load(&path).is_empty());
    }
}
