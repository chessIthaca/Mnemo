// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The kNN training-log plumbing — the shared way the kernel writes and names
//! the labelled JSONL corpora under `~/.mnemo/laya/training/` (plan d834ee41).
//!
//! Nothing here classifies. This module survived the Laya classifier's
//! removal because the kNN overlays ([`super::route_knn::RouteKnn`], the
//! failure-triage overlay) still learn from rows appended through
//! [`append_row`], still read [`training_log_dir`] for the log the app keeps
//! in that one directory, and still reach the app's live embedding backend
//! through [`EmbedderGetter`]. The on-disk directory keeps its historical
//! `laya` component: the dispatch-routing log is the learned corpus and must
//! keep accumulating across the removal, with no migration.
//!
//! Both writes are best-effort by design — a log failure never fails a turn,
//! because training data must never break the work it is learning from.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::config::global_config_dir;
use crate::memory::embedder::Embedder;

/// The training log's home: `~/.mnemo/laya/training/`.
pub fn training_log_dir() -> PathBuf {
    global_config_dir().join("laya").join("training")
}

/// How the kNN overlays reach the app's LIVE embedder: a fresh snapshot per
/// classification, so a Settings-driven or background embedder swap (the
/// bundled-model load) flows into an overlay with no rewire of its own.
/// The app passes a closure over the memory store's shared embedder slot
/// (mirroring the `MemoryStore::now` closure pattern); tests pass closures
/// over stub embedders.
pub type EmbedderGetter = Arc<dyn Fn() -> Arc<dyn Embedder> + Send + Sync>;

/// A unique-enough id joining one turn's decision and outcome rows
/// (`<unix-millis>-<agent_id>`).
pub fn new_turn_id(agent_id: &str) -> String {
    format!("{}-{agent_id}", now_millis())
}

/// Append one row to `path` (JSONL). Best-effort by design: a log write
/// failure is swallowed -- training data must never fail a turn.
pub fn append_row<T: Serialize>(path: &Path, row: &T) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(line) = serde_json::to_string(row) else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(file, "{line}");
    }
}

/// Unix milliseconds now (0 when the clock is before the epoch -- a log
/// timestamp must never panic). Public so the turn stamps its decision and
/// outcome rows from the same clock.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn training_log_dir_unchanged() {
        // The learned corpus keeps its historical path: no migration.
        let dir = training_log_dir();
        assert!(dir.ends_with(Path::new("laya").join("training")));
        assert!(dir.starts_with(crate::config::global_config_dir()));
    }

    #[test]
    fn append_row_appends_one_json_line_and_creates_the_parent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("deeper").join("rows.jsonl");
        assert!(!path.parent().expect("parent").exists());

        append_row(&path, &serde_json::json!({"label": "high"}));
        append_row(&path, &serde_json::json!({"label": "routine"}));

        let text = std::fs::read_to_string(&path).expect("log readable");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            let row: serde_json::Value = serde_json::from_str(line).expect("json line");
            assert!(row.get("label").is_some());
        }
    }
}
