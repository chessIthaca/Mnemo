// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The governed-files map names only real files.
//!
//! `.coding/openspec/config.yaml` maps a capability to the repo-relative
//! source files whose changes need a spec delta for that capability (see
//! `src/app/openspec/schema.rs` — `OpenSpecConfig::governed_files`). A dead
//! entry silently narrows that gate: the file it names no longer exists, so
//! the capability stops noticing changes to the code that really carries its
//! behaviour, and the list starts reading like documentation of a product
//! that is gone (deletions such as `laya_settings.rs`,
//! `failure_triage*.rs` and `model_routing.rs` left exactly that gap).
//!
//! This ratchet loads the project configuration through the same loader the
//! plan board uses, then requires every entry to name something that exists:
//!
//! - an exact path must be an existing file (directories are refused — the
//!   gate compares file paths, not folders);
//! - a glob entry (`*`, `?` or `[`) must match at least one existing file.
//!
//! Every dead entry is reported with its capability, so one run names the
//! whole cleanup instead of the first problem.

use std::path::{Path, PathBuf};

use mnemo::app::openspec::schema::OpenSpecConfig;

/// True when a governed-files entry is a glob rather than an exact path.
///
/// The same three characters cargo's and glob's pattern syntax reserves:
/// `*` (any run), `?` (one character) and `[` (a character class).
fn is_glob(entry: &str) -> bool {
    entry.contains('*') || entry.contains('?') || entry.contains('[')
}

/// Expand a repo-relative glob entry from the repo root and return the files
/// it matches.
///
/// The pattern is built with `/` separators even on Windows — the glob crate
/// accepts them on every platform, and the config entries are documented as
/// `/`-separated. Unreadable directories are skipped: the point of the check
/// is that the entry matches a file, not that every directory is readable.
fn glob_matches(root: &Path, entry: &str) -> Vec<PathBuf> {
    let mut pattern = root.to_string_lossy().replace('\\', "/");
    if !pattern.ends_with('/') {
        pattern.push('/');
    }
    pattern.push_str(entry);
    let Ok(paths) = glob::glob(&pattern) else {
        return Vec::new();
    };
    paths
        .filter_map(Result::ok)
        .filter(|path| path.is_file())
        .collect()
}

/// Every `governed_files` entry in `.coding/openspec/config.yaml` names an
/// existing file or a glob that matches at least one file.
#[test]
fn governed_files_exist_in_the_repo() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = OpenSpecConfig::load(&root.join(".coding").join("openspec"))
        .expect("the project's .coding/openspec/config.yaml should load");
    assert!(
        !config.governed_files.is_empty(),
        "governed_files is empty: the loaded config must be the repository's \
         .coding/openspec/config.yaml, not the empty default"
    );

    let mut dead: Vec<String> = Vec::new();
    let mut entries = 0usize;
    for (capability, governed) in &config.governed_files {
        for entry in governed {
            entries += 1;
            if is_glob(entry) {
                if glob_matches(root, entry).is_empty() {
                    dead.push(format!(
                        "capability '{capability}': glob '{entry}' matches no file"
                    ));
                }
                continue;
            }
            let path = root.join(entry);
            if !path.is_file() {
                let what = if path.is_dir() {
                    "is a directory, not a file"
                } else {
                    "does not exist"
                };
                dead.push(format!("capability '{capability}': '{entry}' {what}"));
            }
        }
    }

    assert!(
        dead.is_empty(),
        "{}/.coding/openspec/config.yaml lists {} governed file(s) that no \
         longer name a real file ({} entries checked). Remove or replace each \
         one so the spec-impact gate keeps covering the code that carries the \
         capability:\n  {}",
        root.display(),
        dead.len(),
        entries,
        dead.join("\n  ")
    );
}
