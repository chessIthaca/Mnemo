+++
title = "file watchers on Windows — notify's default mode opens every created file; a ReFS Dev Drive refuses extended notifications"
created = "2026-12-22"
evidence = "A standalone notify 9.0.0 probe run on 2026-12-22 on C: (NTFS) and D: (ReFS). Test a_new_file_is_never_opened_to_classify_it passes with the fallback on D:."
sources = ["file:src/codegraph/watcher.rs", "test:a_new_file_is_never_opened_to_classify_it", "plan:b670dcdc"]
commit = "9af3c38ce1cb7c3e752c0e2db8c9f28ad5b4edee"
+++

notify 9 (RecommendedWatcher on Windows):
- Default config: on every FILE_ACTION_ADDED notify calls std::fs::metadata on the new file, which opens it, to tell a file from a folder (notify-9.0.0 windows.rs notification_kind). A watch over a tree where a compiler writes (target/) breaks rustc's and the linker's renames and loses incremental builds.
- Config::with_windows_extended_information(true): the kind comes from the notification and nothing is opened. Needs NTFS. On a ReFS Dev Drive (this dev machine's D:, where the repos and TEMP live) watch() fails with "Incorrect function. (os error 1)".
- Config::with_event_kinds(EventKindMask::REMOVE | EventKindMask::ALL_MODIFY): ADDED notifications are dropped before they are classified, so nothing is opened. On ReFS, written, empty, moved-in and new-subfolder files still arrive as Modify(Any). On NTFS, empty and moved-in files are not reported.

So build every new watcher over a tree where builds run through codegraph::watcher::watch_without_opening (extended first, the no-create mask as the fallback), never notify::recommended_watcher. Local Windows tests run the fallback path (tempdirs on ReFS); Windows CI on NTFS runs the extended path.
