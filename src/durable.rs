// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Durable writes for state files that replace an older file by rename.
//!
//! A rename is journaled metadata, but the renamed file's data may still sit
//! only in the OS cache. After a hard reset the rename survives and the data
//! does not, which leaves a file of the right length full of zero bytes (plan
//! 54aef4be: a zeroed `team.json`). A writer that syncs its temp file before
//! the rename closes that window.

use std::io::Write;
use std::path::Path;

/// Write `bytes` to `path`, created or truncated, and sync the data to disk
/// before the file is closed, so a rename of `path` that follows can never
/// outlive a crash without its bytes.
pub fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Sync the directory holding `path`, so a rename into it is durable too.
/// Best effort: on Unix the parent directory is opened and synced and any
/// error is ignored; on Windows this does nothing, since NTFS journals the
/// rename itself.
pub fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    {
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_synced_writes_the_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("state.json");
        write_synced(&path, b"a first, longer content").expect("first write");
        assert_eq!(
            std::fs::read(&path).expect("read the first write"),
            b"a first, longer content"
        );
        // A second write truncates: no tail of the longer content survives.
        write_synced(&path, b"second").expect("replacing write");
        assert_eq!(std::fs::read(&path).expect("read the second write"), b"second");
        // Best effort: neither an existing nor a missing directory panics.
        sync_parent_dir(&path);
        sync_parent_dir(&dir.path().join("missing").join("state.json"));
        sync_parent_dir(Path::new("state.json"));
    }

    #[test]
    fn write_synced_reports_a_missing_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("missing").join("state.json");
        let error = write_synced(&path, b"bytes").expect_err("no directory to write in");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
}
