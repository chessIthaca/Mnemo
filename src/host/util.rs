// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Small host-layer helpers every managed child spawn shares: the
//! installed-binary naming ([`exe_name`]), the directory sampling primitive
//! the embedder downloads use ([`dir_size`]), and the hidden-console
//! `creation_flags` a Windows child gets ([`hide_console_window`]).
//!
//! They lived in `laya.rs` only because the managed Laya runtime was the
//! first spawn that needed all three; the models host and the embedder
//! downloads use the same primitives, so the helpers live here and neither
//! spawner depends on the other.

use std::path::Path;
use std::process::Command;

/// `name.exe` on Windows, `name` elsewhere.
pub fn exe_name(os: &str, name: &str) -> String {
    if os == "windows" {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Recursively sum file sizes under a dir (0 if missing) — the same
/// sampling primitive the embedder downloads use (one impl in the host
/// layer). `pub` like its siblings: with `laya.rs` gone no non-`embeddings`
/// caller exists, and a `pub(crate)` helper would be dead code in a
/// default-feature build.
pub fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total += dir_size(&p);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

/// On Windows, keep the child from flashing a console window; a no-op
/// elsewhere (per-platform branch, not a platform assumption). Shared by
/// every managed-child spawn in the host layer.
pub fn hide_console_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_name_appends_exe_only_on_windows() {
        assert_eq!(exe_name("windows", "uv"), "uv.exe");
        assert_eq!(exe_name("macos", "uv"), "uv");
    }

    #[test]
    fn dir_size_sums_nested_files_and_tolerates_missing_dirs() {
        assert_eq!(dir_size(Path::new("/nonexistent-mnemo-test")), 0);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.bin"), vec![0u8; 1024]).unwrap();
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        std::fs::write(
            dir.path().join("nested").join("b.bin"),
            vec![0u8; 2048],
        )
        .unwrap();
        assert_eq!(dir_size(dir.path()), 1024 + 2048);
    }
}
