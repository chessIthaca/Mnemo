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
//! - a glob entry (`*`, `**` or `?`) must match at least one existing file.
//!
//! The matching itself lives in `src/app/openspec/ownership.rs` (one matcher
//! for the plan gate, the ownership lint and this ratchet). Every dead entry is
//! reported with its capability, so one run names the whole cleanup instead of
//! the first problem.

use std::path::Path;

use mnemo::app::openspec::ownership;
use mnemo::app::openspec::schema::OpenSpecConfig;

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

    let report = ownership::lint(root, &config, &[]).expect("the ownership lint runs");
    let entries: usize = config.governed_files.values().map(Vec::len).sum();
    assert!(
        report.dead_entries.is_empty(),
        "{}/.coding/openspec/config.yaml lists {} governed file(s) that no \
         longer name a real file ({} entries checked). Remove or replace each \
         one so the spec-impact gate keeps covering the code that carries the \
         capability:\n  {}",
        root.display(),
        report.dead_entries.len(),
        entries,
        report
            .dead_entries
            .iter()
            .map(|(capability, entry)| format!("capability '{capability}': '{entry}'"))
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}
