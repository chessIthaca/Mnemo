// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The one-time removal of the retired Laya classifier's files (plan
//! d834ee41, context decision 7). Best-effort: a path that is missing or
//! cannot be removed (a file a still-running old `laya-serve` holds open)
//! is skipped and retried on the next start. Only the listed Laya-only
//! paths are ever touched; the kNN routing log and the learnings import
//! record under `laya/training/` are kept.

use std::path::{Path, PathBuf};

/// Directories directly under `<global>/laya/` only the Laya runtime used:
/// the uv binary (`bin/`), the venv, the HuggingFace cache and the markers.
const LAYA_DIRS: [&str; 4] = ["bin", "venv", "hf", "markers"];

/// Laya-only corpora and records under `<global>/laya/training/`.
const LAYA_TRAINING_FILES: [&str; 6] = [
    "failure_triage.jsonl",
    "routing.jsonl",
    "session_routing.jsonl",
    "reflex.jsonl",
    "tool_choice.jsonl",
    "route_eval.json",
];

/// Files under `<global>/laya/training/` that are NEVER deleted: the kNN
/// routing log and the learnings import record.
pub const KEPT_TRAINING_FILES: [&str; 2] = ["dispatch_routing.jsonl", "learnings_imports.json"];

/// Whether a loose entry directly under `<global>/laya/` is a Laya leftover:
/// a fine-tune output (`finetune-*`), a server log (`server-*.log`) or an
/// interrupted uv download (`uv-download-*`).
fn is_loose_laya_entry(name: &str) -> bool {
    name.starts_with("finetune-")
        || (name.starts_with("server-") && name.ends_with(".log"))
        || name.starts_with("uv-download-")
}

/// Remove the retired Laya files under `global_dir` (the `~/.mnemo` home);
/// returns how many top-level paths were removed. Never fails.
pub fn cleanup_laya_artifacts(global_dir: &Path) -> usize {
    let laya = global_dir.join("laya");
    let mut removed = 0;
    for name in LAYA_DIRS {
        removed += remove_entry(&laya.join(name));
    }
    if let Ok(entries) = std::fs::read_dir(&laya) {
        let mut loose: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_loose_laya_entry)
            })
            .collect();
        loose.sort();
        for path in loose {
            removed += remove_entry(&path);
        }
    }
    let training = laya.join("training");
    for name in LAYA_TRAINING_FILES {
        if KEPT_TRAINING_FILES.contains(&name) {
            continue;
        }
        removed += remove_entry(&training.join(name));
    }
    removed += remove_entry(&global_dir.join("run").join("laya"));
    removed
}

/// Remove one file or directory tree; `1` when it was removed, `0` when it
/// is missing or could not be removed.
fn remove_entry(path: &Path) -> usize {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    let result = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    usize::from(result.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `root/relative` path with every parent directory created.
    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create the parent directory");
        }
        std::fs::write(&path, content).expect("write the fixture file");
    }

    #[test]
    fn cleanup_removes_laya_artifacts_keeps_dispatch_log() {
        let root = tempfile::tempdir().expect("temp dir");
        let laya = root.path().join("laya");
        write(root.path(), "laya/bin/uv.exe", "uv");
        write(root.path(), "laya/venv/Scripts/laya-serve.exe", "serve");
        write(root.path(), "laya/hf/model.bin", "model");
        write(root.path(), "laya/markers/english", "marker");
        write(root.path(), "laya/markers/finetune-english", "marker");
        write(root.path(), "laya/finetune-english/out.bin", "out");
        write(root.path(), "laya/server-123.log", "log");
        write(root.path(), "laya/uv-download-uv.zip", "zip");
        write(root.path(), "laya/keep.txt", "keep");
        write(root.path(), "laya/training/dispatch_routing.jsonl", "{\"event\":\"route\"}\n");
        write(root.path(), "laya/training/learnings_imports.json", "{}");
        for name in LAYA_TRAINING_FILES {
            write(root.path(), &format!("laya/training/{name}"), "retired");
        }
        write(root.path(), "run/laya/watchdog.log", "log");
        write(root.path(), "run/models/lease.json", "{}");

        let removed = cleanup_laya_artifacts(root.path());
        assert_eq!(removed, 14, "4 dirs, the loose leftovers, 6 files, run/laya");

        for gone in [
            "laya/bin",
            "laya/venv",
            "laya/hf",
            "laya/markers",
            "laya/finetune-english",
            "laya/server-123.log",
            "laya/uv-download-uv.zip",
            "run/laya",
        ] {
            assert!(!laya.parent().expect("home").join(gone).exists(), "{gone} survives");
        }
        for name in LAYA_TRAINING_FILES {
            assert!(
                !laya.join("training").join(name).exists(),
                "{name} survives"
            );
        }

        for kept in KEPT_TRAINING_FILES {
            let path = laya.join("training").join(kept);
            let content = std::fs::read_to_string(&path).expect("kept file still exists");
            match kept {
                "dispatch_routing.jsonl" => assert_eq!(content, "{\"event\":\"route\"}\n"),
                _ => assert_eq!(content, "{}"),
            }
        }
        assert!(laya.join("keep.txt").exists(), "an unknown file survives");
        assert!(
            root.path().join("run/models/lease.json").exists(),
            "the models lease survives"
        );

        assert_eq!(cleanup_laya_artifacts(root.path()), 0, "idempotent");
    }

    #[test]
    fn cleanup_tolerates_missing_dir() {
        let root = tempfile::tempdir().expect("temp dir");
        assert_eq!(cleanup_laya_artifacts(&root.path().join("absent")), 0);
        assert_eq!(cleanup_laya_artifacts(root.path()), 0);
    }

    #[test]
    fn kept_files_are_never_in_the_delete_list() {
        for kept in KEPT_TRAINING_FILES {
            assert!(!LAYA_TRAINING_FILES.contains(&kept), "{kept} is on the delete list");
            assert!(!is_loose_laya_entry(kept), "{kept} is a loose leftover");
        }
    }
}
