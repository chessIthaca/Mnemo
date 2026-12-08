+++
title = "Windows-only error handling without #[cfg(windows)] (the policy ratchet)"
created = "2026-12-08"
evidence = "The full checks failed on policy::cfg_windows_stays_in_known_files after a held_by_another_process helper was added under #[cfg(windows)]. They passed once is_transient compared raw_os_error with no cfg, and the test a_held_ledger_file_is_retried covers that."
sources = ["file:tests/integration/policy.rs:341", "file:src-tauri/src/mnemo2/team/persistence.rs", "test:a_held_ledger_file_is_retried", "test:cfg_windows_stays_in_known_files"]
commit = "80087e83160e089a97d9eb245482e8e8336174d0"
+++

`tests/integration/policy.rs` `cfg_windows_stays_in_known_files` fails `cargo test --workspace` when any file under src/, src-tauri/src/ or src-tauri/mnemo2-app/src has a `cfg(...)` or `cfg!(...)` naming `windows`, unless the file is listed in `WINDOWS_CFG_FILES` with a reason. Test files count too, including `#[cfg(windows)]` on an ignored test. The only sanctioned Windows-only feature is the WebView2 Browser pane; everything else must build and behave on macOS.

How to handle a Windows-specific OS error (sharing violation 32, lock violation 33, access denied 5), which std does not map to `ErrorKind::PermissionDenied`:
- Compare `err.raw_os_error()` with named constants, with no cfg at all. On Unix, errno 32 is EPIPE and 33 is EDOM, which no file read, link, rename or remove returns, so the check does nothing there.
- Say so in a comment.
- Precedents: `is_transient` in src-tauri/src/mnemo2/team/persistence.rs, and `retry_transient_removal` in src-tauri/src/mnemo2/team/tests/remote_tests.rs.
- Test it deterministically: feed the retry helper closures returning `std::io::Error::from_raw_os_error(code)` and count the calls. Don't use a `share_mode(0)` lock test, which needs `std::os::windows` and therefore a cfg.

Platform splits that don't name windows, such as `cfg(unix)` / `cfg(not(unix))`, are not flagged. `mnemo::durable::sync_parent_dir` uses that split.
