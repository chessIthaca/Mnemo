// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! OS file-watcher for CodeGraph — keeps the graph fresh on every edit.
//!
//! [`CodeGraph::index`] is incremental (content-hash gated: only changed files
//! are re-parsed) but otherwise only runs at startup and on a manual
//! `codegraph_refresh`. This module bridges that gap with an OS-level file
//! watcher ([`notify::RecommendedWatcher`]) over the project root: any create/
//! modify/remove of a source file marks the tree dirty, and a short debounce
//! after the last event of a burst triggers one incremental `index()` pass.
//!
//! Because it watches the *filesystem*, it catches edits from every source —
//! the agent's `file_edit`/`file_write`/`file_append` tools, a human editor,
//! `git checkout`/merge — without those paths needing to know the graph
//! exists. Event filtering reuses the search tool's exclusion rules
//! (`is_ignored_component` plus the shared app-store predicate), so build
//! output, dependencies, VCS metadata, and the app's own SQLite stores never
//! trigger a re-index — while every other indexed file, `.coding/` artifacts
//! included, does.
//!
//! The watcher is best-effort: a watcher that fails to start, a burst that
//! races an in-progress index, or an indexing failure are all logged and
//! skipped — the graph simply stays one pass behind, never a fatal error.
//!
//! On Windows the watcher never lets notify open a file it reports about:
//! notify's default notification mode opens each created file to tell a file
//! from a folder, which breaks compilers' renames under `target/` and throws
//! away their incremental builds. [`watch_without_opening`] asks for extended
//! notifications first — the kind then comes from the notification itself —
//! and falls back to a watch without create notifications where the volume
//! refuses them (a ReFS Dev Drive, for example); a new file still arrives
//! there through the modify events its write produces. Other systems keep
//! the notify defaults.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc as tokio_mpsc;

use crate::codegraph::CodeGraph;

/// Whether `path` should trigger a re-index: any file the content index
/// covers — i.e. one that does not pass through an ignored directory, the
/// path-scoped `.coding/logs` / `.coding/tmp` dirs (backlog c439dda0), or
/// the app's own SQLite store family under `.coding/`.
///
/// Mirrors `walk_searchable`'s coverage (the content index holds every
/// searchable file, not just parseable source — review C1), so a docs/config
/// edit refreshes its FTS rows too. `search::is_coding_data_file` is the
/// single shared predicate behind BOTH sides of that mirror: `.coding/`
/// artifacts (knowledge, plans, reviews, skills, backlog.jsonl) ARE watched,
/// so a write there refreshes its own rows within the debounce instead of
/// waiting for the next unrelated pass; only the graph + memory DBs stay
/// unwatched, because an index pass writes those itself (watching them would
/// re-index forever).
///
/// Symlink-tolerant: FSEvents (macOS) delivers event paths with symlinks
/// resolved, so a watched root under a symlinked path (every macOS
/// tempdir: /var → /private/var) is also matched in its canonical form —
/// see the fallback inside.
fn is_indexable_path(path: &Path, root: &Path) -> bool {
    fn under_base(path: &Path, base: &Path) -> bool {
        let rel = match path.strip_prefix(base) {
            Ok(r) => r,
            Err(_) => return false, // outside base — never react
        };
        for component in rel.components() {
            if let std::path::Component::Normal(name) = component {
                if crate::tool::agent::search::is_ignored_component(&name.to_string_lossy()) {
                    return false;
                }
            }
        }
        // Beyond the search ignore rules the ONLY exclusions are the app's
        // own SQLite store family under `.coding/` (codegraph + memory DBs
        // and their -wal/-shm/-journal sidecars) and the path-scoped
        // `.coding/logs` + `.coding/tmp` dirs (backlog c439dda0 — the
        // session JSONL streams and red-check scratch are unsearchable
        // noise, so writes there must not fire re-index passes either):
        // an index pass writes the graph DB itself, so watching it would
        // self-trigger a reindex loop forever. Every other `.coding/`
        // file (knowledge, plans, reviews, skills, backlog.jsonl) IS
        // watched — the trigger set equals the content index's coverage,
        // so a write there refreshes its own rows instead of waiting for
        // an unrelated source edit to trigger a pass.
        if crate::tool::agent::search::is_under_ignored_dir_path(rel) {
            return false;
        }
        !crate::tool::agent::search::is_coding_data_file(rel)
    }
    if under_base(path, root) {
        return true;
    }
    // FSEvents (macOS) delivers event paths with every symlink resolved —
    // a watched root that itself sits under a symlink (every macOS
    // tempdir: /var → /private/var) then never prefix-matches, and the
    // watcher silently filters ALL events out (both watcher tests failed
    // this way on the macOS CI leg, run 35521221353). Retry against the
    // canonicalized root; on Windows the raw prefix already matched (or
    // the path is genuinely outside), so the fallback is inert there.
    match std::fs::canonicalize(root) {
        Ok(canonical) => canonical.as_path() != root && under_base(path, &canonical),
        Err(_) => false,
    }
}

/// Whether an event kind represents a content change worth re-indexing for
/// (create / modify / remove / rename). Metadata-only and access events are
/// ignored — they cannot change the graph.
fn is_change_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

/// Start an OS watch on `path` that never opens the files it reports.
///
/// notify's default Windows mode opens each newly created file to learn
/// whether it is a file or a folder (the non-extended notification carries no
/// attributes), which breaks compilers' renames under `target/` and throws
/// away their incremental builds. On Windows this asks for extended
/// notifications first — the kind comes from the notification itself — and
/// falls back to a watch without create notifications where the volume
/// refuses them (a ReFS Dev Drive, for example), logging one line. Every
/// other system keeps the notify defaults, because FSEvents can report a new
/// file as a single create event.
pub fn watch_without_opening<F>(
    handler: F,
    path: &Path,
    mode: RecursiveMode,
) -> notify::Result<RecommendedWatcher>
where
    F: notify::EventHandler + Clone,
{
    // `RecommendedWatcher::new` consumes the handler even when it fails, so
    // the extended attempt gets a clone and the fallback the original.
    #[cfg(windows)]
    {
        let extended = RecommendedWatcher::new(handler.clone(), extended_config()).and_then(
            |mut watcher| {
                watcher.watch(path, mode)?;
                Ok(watcher)
            },
        );
        match extended {
            Ok(watcher) => return Ok(watcher),
            Err(error) => eprintln!(
                "codegraph: extended watch notifications unavailable for {} ({error}); watching without create notifications",
                path.display()
            ),
        }
        let mut watcher = RecommendedWatcher::new(handler, no_create_config())?;
        watcher.watch(path, mode)?;
        Ok(watcher)
    }
    #[cfg(not(windows))]
    {
        let mut watcher = RecommendedWatcher::new(handler, notify::Config::default())?;
        watcher.watch(path, mode)?;
        Ok(watcher)
    }
}

/// Extended notifications: the OS reports whether a created entry is a file or
/// a folder in the notification itself, so nothing is opened. Needs NTFS;
/// `watch()` refuses a ReFS Dev Drive.
#[cfg(windows)]
fn extended_config() -> notify::Config {
    notify::Config::default().with_windows_extended_information(true)
}

/// Fallback for a volume that refuses extended notifications: drop create
/// notifications before notify classifies them, so nothing is opened. New
/// file writes still arrive as modify events.
#[cfg(windows)]
fn no_create_config() -> notify::Config {
    notify::Config::default()
        .with_event_kinds(notify::EventKindMask::REMOVE | notify::EventKindMask::ALL_MODIFY)
}

/// A running CodeGraph file watcher. Holds the OS watcher alive — dropping
/// this struct stops watching. Construct with [`GraphWatcher::spawn`].
pub struct GraphWatcher {
    /// The OS watcher. Held only to keep the watch alive; events arrive on the
    /// channel consumed by the spawned debounce task.
    _watcher: RecommendedWatcher,
    /// Handle to the debounce/index task. `Some` when the caller's Tokio
    /// runtime spawned it (dropping the runtime cancels it); `None` when it
    /// runs on a dedicated thread with its own runtime. Either way the loop
    /// ends when this struct is dropped and the channel closes.
    _task: Option<tokio::task::JoinHandle<()>>,
}

impl GraphWatcher {
    /// Start watching `root` (recursively) and debounce change bursts into
    /// incremental [`CodeGraph::index`] passes.
    ///
    /// Events for indexable source files set a dirty flag and reset the
    /// debounce timer; when `debounce` elapses with no further events, one
    /// `index()` pass runs on the blocking pool. If the graph is already
    /// indexing (e.g. a manual refresh or the startup pass is still running),
    /// the loop waits for that pass to finish before starting — passes never
    /// run concurrently, and a burst is never lost (the content-hash gate
    /// makes the eventual pass cheap).
    ///
    /// Returns `Err` when the OS watcher cannot be created or the root cannot
    /// be watched (the caller logs this and continues without auto-refresh).
    pub fn spawn(
        graph: Arc<CodeGraph>,
        root: PathBuf,
        debounce: Duration,
    ) -> Result<Self, notify::Error> {
        // Bridge notify's synchronous callback into async via an unbounded
        // tokio channel: `UnboundedSender::send` is a plain sync call (no
        // await), so it is safe to use directly in the watcher callback.
        let (tx, rx) = tokio_mpsc::unbounded_channel::<notify::Result<notify::Event>>();
        let watcher = watch_without_opening(
            move |res| {
                // Best-effort: if the debounce task has gone away, drop the event.
                let _ = tx.send(res);
            },
            &root,
            RecursiveMode::Recursive,
        )?;

        let task_root = root.clone();
        // The debounce task only borrows the graph: it holds a `Weak` and
        // upgrades it for one pass at a time, so the graph (and its open
        // SQLite files) closes as soon as its owner drops it, without
        // waiting for this task to notice the closed channel.
        let graph = Arc::downgrade(&graph);
        // Run the debounce loop on a Tokio runtime. Most callers are already
        // inside one (the headless engine, tests), but a host may build its
        // brain from a context with NO reactor (e.g. an app's setup hook on
        // the main thread) — a bare `tokio::spawn` panics
        // ("no reactor running"), crashing the app on startup. Fall back to
        // a dedicated thread with its own single-threaded runtime: the loop
        // is one task that exits when the channel closes (watcher dropped),
        // so the thread terminates on its own and never needs a handle.
        let task = match tokio::runtime::Handle::try_current() {
            Ok(handle) => Some(handle.spawn(async move {
                Self::debounce_loop(graph, task_root, rx, debounce).await;
            })),
            Err(_) => {
                let thread = std::thread::Builder::new()
                    .name("codegraph-watcher".to_string())
                    .spawn(move || {
                        let rt = match tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                        {
                            Ok(rt) => rt,
                            Err(e) => {
                                eprintln!("codegraph: watcher runtime failed to start: {e}");
                                return;
                            }
                        };
                        rt.block_on(Self::debounce_loop(graph, task_root, rx, debounce));
                    });
                match thread {
                    Ok(_) => None,
                    Err(e) => {
                        eprintln!("codegraph: watcher thread failed to start: {e}");
                        return Err(notify::Error::generic(&format!(
                            "could not spawn watcher thread: {e}"
                        )));
                    }
                }
            }
        };

        Ok(Self {
            _watcher: watcher,
            _task: task,
        })
    }

    /// The debounce loop: consume watcher events, coalesce a burst, then index.
    async fn debounce_loop(
        graph: std::sync::Weak<CodeGraph>,
        root: PathBuf,
        mut rx: tokio_mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
        debounce: Duration,
    ) {
        loop {
            // Wait for the first event of a burst. `recv` returns None when
            // the watcher is dropped (channel closed) — exit the loop.
            let Some(first) = rx.recv().await else {
                return;
            };
            let mut dirty = Self::event_is_indexable(&first, &root);

            // Coalesce the burst: keep draining until `debounce` passes with
            // no new events. Any event resets the timer so a long edit storm
            // produces ONE index pass at the end, not N.
            loop {
                tokio::time::sleep(debounce).await;
                let mut saw_more = false;
                while let Ok(ev) = rx.try_recv() {
                    saw_more = true;
                    if Self::event_is_indexable(&ev, &root) {
                        dirty = true;
                    }
                }
                if !saw_more {
                    break; // quiet period — the burst is over
                }
            }

            if !dirty {
                continue; // only non-source/ignored paths changed
            }
            // The graph's owner is gone: nothing is left to index.
            let Some(graph) = graph.upgrade() else {
                return;
            };
            // Wait for any in-progress pass (startup or manual refresh) to
            // finish before starting ours — `index()` owns the indexing flag
            // and clears it via a drop guard on EVERY exit path (Ok, Err,
            // panic unwind), so this wait always terminates. Never run two
            // passes concurrently (review Low 1).
            while graph.is_indexing() {
                tokio::time::sleep(debounce).await;
            }
            let g = Arc::clone(&graph);
            let result = tokio::task::spawn_blocking(move || g.index(None)).await;
            match result {
                Ok(Ok(stats)) => {
                    if stats.files_reindexed > 0 || stats.files_pruned > 0 {
                        eprintln!(
                            "codegraph: auto-index — {} re-parsed, {} pruned ({} symbols, {} edges)",
                            stats.files_reindexed, stats.files_pruned, stats.symbols, stats.edges
                        );
                    }
                }
                Ok(Err(e)) => eprintln!("codegraph: auto-index failed: {e}"),
                Err(e) => eprintln!("codegraph: auto-index task panicked: {e}"),
            }
        }
    }

    /// Whether a raw watcher event carries an indexable source-file change.
    /// Error events (watch overflow / errors) are treated as indexable —
    /// better to re-scan than to miss a change.
    fn event_is_indexable(ev: &notify::Result<notify::Event>, root: &Path) -> bool {
        match ev {
            Ok(event) => {
                is_change_kind(&event.kind)
                    && event.paths.iter().any(|p| is_indexable_path(p, root))
            }
            // A watch error (e.g. queue overflow) could mean missed events —
            // conservatively re-index rather than serve a stale graph.
            Err(_) => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn is_indexable_path_accepts_any_file_and_rejects_ignored() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();
        assert!(is_indexable_path(&root.join("a.rs"), root));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/b.tsx"), "export const B = 1;").unwrap();
        assert!(is_indexable_path(&root.join("src/b.tsx"), root));
        // Non-source files are watched too — the content index covers every
        // searchable file (review C1), so a docs/config edit must refresh it.
        std::fs::write(root.join("notes.md"), "# n").unwrap();
        assert!(
            is_indexable_path(&root.join("notes.md"), root),
            "non-source text files are indexable"
        );
        // Ignored dir.
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("target/x.rs"), "fn x() {}").unwrap();
        assert!(!is_indexable_path(&root.join("target/x.rs"), root));
        // .worktrees/ — app-managed worktrees (linked worktrees
        // under the main tree, each a duplicate copy). A worktree's own
        // .coding/codegraph.db is written continuously by that worktree's
        // index passes and must not trigger a main-tree pass.
        std::fs::create_dir_all(root.join(".worktrees/agent-abcd12/.coding")).unwrap();
        std::fs::create_dir_all(root.join(".worktrees/agent-abcd12/src")).unwrap();
        std::fs::write(
            root.join(".worktrees/agent-abcd12/.coding/codegraph.db"),
            "db",
        )
        .unwrap();
        std::fs::write(
            root.join(".worktrees/agent-abcd12/src/b.tsx"),
            "export const B = 1;",
        )
        .unwrap();
        assert!(
            !is_indexable_path(&root.join(".worktrees/agent-abcd12/.coding/codegraph.db"), root),
            "a worktree DB write must not trigger a main-tree pass"
        );
        assert!(
            !is_indexable_path(&root.join(".worktrees/agent-abcd12/src/b.tsx"), root),
            "no file under a worktree directory is watched from the main tree"
        );
        // `.coding/` artifacts ARE watched — only the app's SQLite stores
        // are not (asserted above). Per-instance local state is written once
        // per launch (src/instance_marker.rs) or on plan-step transitions,
        // so the churn the old blanket exclusion feared is not real — while
        // leaving it unwatched is exactly what let these files go stale.
        std::fs::create_dir_all(root.join(".coding/plans")).unwrap();
        std::fs::write(root.join(".coding/plans/stack.json"), "{}").unwrap();
        assert!(
            is_indexable_path(&root.join(".coding/plans/stack.json"), root),
            "per-instance local state is watched so it cannot go stale"
        );
        assert!(!is_indexable_path(&root.join(".coding/codegraph.db"), root));
        assert!(!is_indexable_path(&root.join(".coding/memory.db-wal"), root));
        // The trigger set mirrors the index's coverage: every OTHER
        // `.coding/` file IS watched, so a knowledge/plan/review/backlog
        // write refreshes its own rows instead of waiting for an unrelated
        // edit to trigger a pass.
        std::fs::create_dir_all(root.join(".coding/knowledge")).unwrap();
        std::fs::create_dir_all(root.join(".coding/reviews")).unwrap();
        std::fs::write(root.join(".coding/knowledge/k.md"), "# k").unwrap();
        std::fs::write(root.join(".coding/reviews/r.md"), "# r").unwrap();
        std::fs::write(root.join(".coding/backlog.jsonl"), "{}\n").unwrap();
        assert!(
            is_indexable_path(&root.join(".coding/knowledge/k.md"), root),
            "a .coding/ knowledge artifact must trigger a pass"
        );
        assert!(
            is_indexable_path(&root.join(".coding/reviews/r.md"), root),
            "a .coding/ review artifact must trigger a pass"
        );
        assert!(
            is_indexable_path(&root.join(".coding/backlog.jsonl"), root),
            "the backlog store must trigger a pass"
        );
        // Outside root.
        let other = tempdir().unwrap();
        assert!(!is_indexable_path(&other.path().join("o.rs"), root));
        // Root-relative guard (green before AND after the .worktrees fix):
        // a root that IS itself a worktree path stays watched — the fix
        // must not blind a worktree session's own watcher.
        let wt_root = root.join(".worktrees/agent-abcd12");
        std::fs::create_dir_all(wt_root.join("src")).unwrap();
        std::fs::write(wt_root.join("src/own.tsx"), "export const O = 1;").unwrap();
        assert!(
            is_indexable_path(&wt_root.join("src/own.tsx"), &wt_root),
            "a worktree instance's own root must stay watched"
        );
    }

    /// Regression (macOS CI leg, run 35521221353): FSEvents delivers
    /// event paths with every symlink resolved, so a watched root that
    /// sits under a symlink (every macOS tempdir: /var → /private/var)
    /// never prefix-matched its own events — the watcher filtered ALL of
    /// them out and both watcher tests failed with "watcher must
    /// auto-index…". The filter must accept an event path under the
    /// canonical form of the root. Unix-only: building the alias takes a
    /// symlink; the defect is FSEvents-specific (on Windows notify
    /// delivers the watched root's own form and the raw prefix matches).
    #[cfg(unix)]
    #[test]
    fn is_indexable_path_accepts_canonical_event_paths() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        // An alias of the root — the not-yet-canonical form the watcher
        // is handed.
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        // The event path in canonical form, as FSEvents delivers it.
        let canonical = std::fs::canonicalize(&alias).unwrap();
        let event = canonical.join("src").join("b.rs");
        assert!(
            is_indexable_path(&event, &alias),
            "a canonical event path must match its symlinked root"
        );
        // The canonical root matches directly (the fast path).
        assert!(is_indexable_path(&event, &canonical));
        // The ignored-dir filtering holds through the canonical form too.
        assert!(!is_indexable_path(&canonical.join("target/x.rs"), &alias));
    }

    #[test]
    fn change_kind_filters_metadata_and_access() {
        use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind};
        assert!(is_change_kind(&EventKind::Create(CreateKind::File)));
        assert!(is_change_kind(&EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Content
        ))));
        assert!(!is_change_kind(&EventKind::Access(AccessKind::Read)));
        assert!(!is_change_kind(&EventKind::Access(AccessKind::Close(
            AccessMode::Write
        ))));
    }

    #[test]
    fn watcher_spawns_and_indexes_outside_runtime() {
        // Regression: the production call site (Tauri `.setup()` hook, main
        // thread) has NO Tokio runtime. `GraphWatcher::spawn` used to call a
        // bare `tokio::spawn` there and panic with "no reactor running",
        // crashing the app on startup. It must fall back to its own
        // thread+runtime instead. This test deliberately runs with no runtime
        // (plain #[test], not #[tokio::test]).
        let dir = tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("a.rs"), "pub fn alpha() {}").unwrap();
        let graph = Arc::new(CodeGraph::open_in_memory(root.clone()).unwrap());
        graph.index(None).unwrap();

        let _watcher =
            GraphWatcher::spawn(Arc::clone(&graph), root.clone(), Duration::from_millis(100))
                .expect("spawn watcher");

        std::fs::write(root.join("b.rs"), "pub fn beta() {}").unwrap();

        // Poll with std sleeps — the fallback runtime drives the loop on
        // its own thread. 200 × 50ms = 10s: FSEvents (macOS) delivers
        // events after a latency window, so the poll must outlast it.
        let mut found = false;
        for _ in 0..200 {
            let view = graph.view().unwrap();
            if !view.resolve("beta").is_empty() {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(found, "watcher must auto-index outside a Tokio runtime");
    }

    #[tokio::test]
    async fn watcher_reindexes_on_new_source_file() {
        let dir = tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // Seed one file + initial index.
        std::fs::write(root.join("a.rs"), "pub fn alpha() {}").unwrap();
        let graph = Arc::new(CodeGraph::open_in_memory(root.clone()).unwrap());
        graph.index(None).unwrap();

        let _watcher =
            GraphWatcher::spawn(Arc::clone(&graph), root.clone(), Duration::from_millis(100))
                .expect("spawn watcher");

        // Create a new source file — the watcher should pick it up and index it.
        std::fs::write(root.join("b.rs"), "pub fn beta() {}").unwrap();

        // Poll for the new symbol (bounded so a broken watcher fails
        // fast). 200 × 50ms = 10s: FSEvents (macOS) delivers events after
        // a latency window, so the poll must outlast it.
        let mut found = false;
        for _ in 0..200 {
            let view = graph.view().unwrap();
            if !view.resolve("beta").is_empty() {
                found = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(found, "watcher must auto-index the new file's symbol");
    }

    /// Regression (content-index staleness ROOT CAUSE, 2027-01-25): a write
    /// to a `.coding/` artifact the content index covers fired NO watcher
    /// event, so its rows could only refresh when an unrelated non-`.coding`
    /// edit happened to trigger a pass — permanently stale in an
    /// artifact-heavy session (plans, memories, reviews). The trigger set
    /// must equal the index's coverage: only the app's own SQLite stores
    /// under `.coding/` stay unwatched, because an index pass writes those
    /// itself (watching them would re-index forever).
    #[tokio::test]
    async fn watcher_reindexes_on_new_coding_artifact() {
        let dir = tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("a.rs"), "pub fn alpha() {}").unwrap();
        let graph = Arc::new(CodeGraph::open_in_memory(root.clone()).unwrap());
        graph.index(None).unwrap();

        let _watcher =
            GraphWatcher::spawn(Arc::clone(&graph), root.clone(), Duration::from_millis(100))
                .expect("spawn watcher");

        // Write a `.coding/` knowledge artifact — the watcher must pick it up.
        std::fs::create_dir_all(root.join(".coding/knowledge")).unwrap();
        std::fs::write(
            root.join(".coding/knowledge/live-artifact.md"),
            "# live artifact\ncodingartifactmarker\n",
        )
        .unwrap();

        // Poll the content index (bounded so a broken watcher fails fast).
        // 200 × 50ms = 10s: FSEvents (macOS) delivers events after a latency
        // window, so the poll must outlast it.
        let mut found = false;
        for _ in 0..200 {
            if !graph
                .search_content("codingartifactmarker", 10)
                .unwrap()
                .is_empty()
            {
                found = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            found,
            "a .coding/ artifact write must trigger a watcher pass"
        );
    }

    /// Regression (Windows): notify's default non-extended mode opens each
    /// newly created file to tell a file from a folder — every file the
    /// compiler wrote under `target/` included — which breaks its renames and
    /// throws away incremental builds. The watcher must classify a vanished
    /// file without opening it, so the file never surfaces as
    /// `Create(CreateKind::Any)` (what notify emits when its open finds the
    /// path gone), while the change is still reported.
    #[cfg(windows)]
    #[test]
    fn a_new_file_is_never_opened_to_classify_it() {
        use notify::event::CreateKind;
        use std::sync::mpsc;
        use std::sync::Mutex;

        /// Forwards every event to the test; blocks on the first event until
        /// the test releases the gate, so notify's thread cannot read the
        /// next notification while `b.txt` is created and removed.
        #[derive(Clone)]
        struct GatedHandler {
            tx: mpsc::Sender<notify::Result<notify::Event>>,
            gate: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
        }

        impl notify::EventHandler for GatedHandler {
            fn handle_event(&mut self, event: notify::Result<notify::Event>) {
                let _ = self.tx.send(event);
                let gate = self.gate.lock().unwrap().take();
                if let Some(gate) = gate {
                    let _ = gate.recv_timeout(Duration::from_secs(10));
                }
            }
        }

        let dir = tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let handler = GatedHandler {
            tx,
            gate: Arc::new(Mutex::new(Some(release_rx))),
        };
        let _watcher = watch_without_opening(handler, dir.path(), RecursiveMode::Recursive)
            .expect("start the guarded watch");

        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        // The first event puts notify's thread in the handler's gate, so the
        // next two operations happen before their notifications are read.
        let _first = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a.txt must produce an event");

        std::fs::write(dir.path().join("b.txt"), "b").unwrap();
        std::fs::remove_file(dir.path().join("b.txt")).unwrap();
        let _ = release_tx.send(());

        // Drain for 2 s.
        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(ev)) => events.push(ev),
                Ok(Err(_)) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        let b_events: Vec<_> = events
            .iter()
            .filter(|ev| {
                ev.paths
                    .iter()
                    .any(|p| p.file_name().is_some_and(|n| n.to_str() == Some("b.txt")))
            })
            .collect();
        assert!(
            !b_events.is_empty(),
            "the watcher must still report the vanished b.txt"
        );
        // `Create(CreateKind::Any)` is what notify emits when it opened the
        // path to classify it and found it gone — the open that must never
        // happen.
        assert!(
            !b_events
                .iter()
                .any(|ev| matches!(ev.kind, EventKind::Create(CreateKind::Any))),
            "a vanished file must never be reported as Create(Any): {b_events:?}"
        );
    }

    /// The fallback watch (no create notifications) still reports a newly
    /// written file — its write arrives as a modify, which is what makes the
    /// fallback acceptable on a ReFS Dev Drive.
    #[cfg(windows)]
    #[test]
    fn the_fallback_watch_still_reports_a_new_file() {
        use std::sync::mpsc;

        let dir = tempdir().unwrap();
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            no_create_config(),
        )
        .expect("build the fallback watcher");
        watcher
            .watch(dir.path(), RecursiveMode::Recursive)
            .expect("start the fallback watch");

        std::fs::write(dir.path().join("c.txt"), "c").unwrap();

        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut saw_c = false;
        while !saw_c && std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Ok(ev)) => {
                    if ev.paths.iter().any(|p| {
                        p.file_name().is_some_and(|n| n.to_str() == Some("c.txt"))
                    }) {
                        saw_c = true;
                    }
                    events.push(ev);
                }
                Ok(Err(_)) => {}
                Err(_) => {}
            }
        }
        assert!(saw_c, "the fallback watch must still report c.txt");
        // Keep draining briefly to catch a late event of any other kind.
        let drain_deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < drain_deadline {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(ev)) => events.push(ev),
                Ok(Err(_)) => {}
                Err(_) => {}
            }
        }
        assert!(
            events.iter().all(|ev| !matches!(ev.kind, EventKind::Create(_))),
            "a watch without create notifications must never emit a Create event: {events:?}"
        );
    }
}
