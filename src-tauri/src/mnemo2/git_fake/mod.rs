// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `FakeGit`: an in-memory [`Git`] for logic tests (plan 347f4f78, design
//! `.coding/openspec/changes/git-seam/design.md` §3).
//!
//! Commits, trees, refs, indexes and worktree registrations live in memory;
//! working trees are real directories the fake reads and writes with
//! `std::fs`, so tests and the code under test edit files exactly as with real
//! git. Each fake checkout's `.git` is a tripwire file pointing at a path that
//! never exists, so a stray real `git` dies with "not a git repository"
//! instead of walking up into the Mnemo checkout that holds `target/`.
//!
//! What the fake does not model returns [`GitError::Unsupported`], never a
//! silent default. `contract_tests.rs` runs every modelled operation against
//! real git too and requires equal observations.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::sync::{Arc, Mutex, MutexGuard};

use mnemo::project::git_seam::{
    Clean, Git, GitError, GitResult, MergeOutcome, StatusEntry, Untracked, WorktreeEntry,
};

#[cfg(test)]
mod contract_tests;
mod ignore;

use ignore::Ignore;

/// The fake's common directory inside the main checkout.
const COMMON_DIR: &str = ".fakegit";
/// git's binary sniffing window: a NUL in the first 8000 bytes means binary.
const BINARY_SNIFF: usize = 8000;

pub(crate) struct FakeGit {
    // never held across an .await
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    repos: Vec<Repo>,
    /// Every typed call, in order: (method name, canonical root).
    calls: Vec<(&'static str, PathBuf)>,
    /// Injected failures: the next call of `op` under `root` returns `error`.
    failures: Vec<(&'static str, PathBuf, GitError)>,
    /// Canned answers for `run`: (args prefix, Output).
    stubs: Vec<(Vec<String>, Output)>,
    /// Scripted changes that land before a later call answers.
    hooks: Vec<Hook>,
    next_commit: u64,
}

/// A scripted change to the fake's state: `change` runs just before the
/// `nth` (1-based, counted from when the hook was added) call of `op` under
/// `root` answers, as if someone else had acted on the repository between two
/// calls (an agent committing on a branch while a check run reads HEAD).
struct Hook {
    op: &'static str,
    root: PathBuf,
    /// Matching calls still to pass before `change` runs.
    remaining: usize,
    change: Box<dyn FnOnce(&mut FakeState) + Send>,
}

struct Repo {
    /// Canonical main checkout.
    main: PathBuf,
    /// `<main>/.fakegit`, a real directory: `info/exclude` lives here.
    common_dir: PathBuf,
    /// sha -> commit.
    commits: BTreeMap<String, Commit>,
    /// "refs/heads/main" -> sha; also refs/mnemo/...
    refs: BTreeMap<String, String>,
    /// [0] is the main checkout.
    worktrees: Vec<Worktree>,
}

struct Commit {
    parents: Vec<String>,
    tree: Tree,
    message: String,
    /// Creation order, for deterministic walks.
    seq: u64,
}

/// Repo-relative '/' path -> file bytes.
type Tree = BTreeMap<String, Arc<[u8]>>;

struct Worktree {
    /// Canonical.
    path: PathBuf,
    head: Head,
    /// The staging area.
    index: Tree,
    /// Set by a conflicting merge until abort.
    merge_head: Option<String>,
    conflict_paths: Vec<String>,
}

/// Branch = short name; an unborn branch is a `Branch` with no ref.
#[derive(Clone)]
enum Head {
    Branch(String),
    Detached(String),
}

// ---- errors ----

fn failed(args: &[&str], code: i32, stderr: impl Into<String>) -> GitError {
    GitError::Failed {
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        code: Some(code),
        stderr: stderr.into(),
        stdout: String::new(),
    }
}

fn unsupported(op: &'static str, detail: impl Into<String>) -> GitError {
    GitError::Unsupported {
        op,
        detail: detail.into(),
    }
}

fn io_failed(args: &[&str], path: &Path, error: std::io::Error) -> GitError {
    failed(args, 128, format!("fatal: {}: {error}", path.display()))
}

fn not_a_repository(root: &Path) -> GitError {
    failed(
        &["rev-parse"],
        128,
        format!(
            "fatal: not a git repository (or any of the parent directories): {}",
            root.display()
        ),
    )
}

fn canonical(path: &Path) -> Option<PathBuf> {
    dunce::canonicalize(path).ok()
}

/// A path's canonical form, or (when it no longer exists) its canonical
/// parent joined with its name.
fn normalized(path: &Path) -> PathBuf {
    if let Some(path) = canonical(path) {
        return path;
    }
    match (path.parent().and_then(canonical), path.file_name()) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

fn disk_path(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0)
}

/// `path` equals `spec` or lies below it (`spec` is a directory).
fn under(path: &str, spec: &str) -> bool {
    spec.is_empty()
        || path == spec
        || (path.len() > spec.len()
            && path.starts_with(spec)
            && path.as_bytes()[spec.len()] == b'/')
}

fn pathspec(spec: &str) -> &str {
    let spec = spec.trim_end_matches('/');
    if spec == "." {
        ""
    } else {
        spec.strip_prefix("./").unwrap_or(spec)
    }
}

// ---- the working tree on disk ----

/// One walk of a worktree's files.
#[derive(Default)]
struct Walk {
    /// Repo-relative file path -> ignored.
    files: BTreeMap<String, bool>,
    /// Nested checkouts (a directory holding a `.git` entry) -> ignored.
    nested: BTreeMap<String, bool>,
    /// Every directory (not nested checkouts), parents before children.
    dirs: Vec<String>,
}

fn walk(root: &Path, ignore: &Ignore) -> GitResult<Walk> {
    let mut walk = Walk::default();
    visit(root, "", ignore, &mut walk)?;
    Ok(walk)
}

fn visit(dir: &Path, prefix: &str, ignore: &Ignore, walk: &mut Walk) -> GitResult<()> {
    let entries = std::fs::read_dir(dir).map_err(|error| io_failed(&["status"], dir, error))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| io_failed(&["status"], dir, error))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    let dir_ignored = !prefix.is_empty() && ignore.is_ignored(prefix, true);
    for name in names {
        if prefix.is_empty() && (name == ".git" || name == COMMON_DIR) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let path = dir.join(&name);
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            if path.join(".git").exists() {
                walk.nested
                    .insert(rel.clone(), ignore.is_ignored(&rel, true));
                continue;
            }
            walk.dirs.push(rel.clone());
            visit(&path, &rel, ignore, walk)?;
        } else {
            if name == ".gitignore" && !prefix.is_empty() && !dir_ignored {
                return Err(unsupported("ignore", format!("nested .gitignore at {rel}")));
            }
            walk.files
                .insert(rel.clone(), ignore.is_ignored(&rel, false));
        }
    }
    Ok(())
}

fn read_file(root: &Path, rel: &str) -> GitResult<Arc<[u8]>> {
    let path = disk_path(root, rel);
    std::fs::read(&path)
        .map(Arc::from)
        .map_err(|error| io_failed(&["add"], &path, error))
}

fn read_if_present(root: &Path, rel: &str) -> Option<Vec<u8>> {
    std::fs::read(disk_path(root, rel)).ok()
}

/// Remove now-empty parent directories of `rel`, never `root` itself.
fn prune_parents(root: &Path, rel: &str) {
    let mut parts: Vec<&str> = rel.split('/').collect();
    parts.pop();
    while !parts.is_empty() {
        let dir = disk_path(root, &parts.join("/"));
        if std::fs::remove_dir(&dir).is_err() {
            break;
        }
        parts.pop();
    }
}

fn write_file(root: &Path, rel: &str, bytes: &[u8]) -> GitResult<()> {
    let path = disk_path(root, rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io_failed(&["checkout"], parent, error))?;
    }
    std::fs::write(&path, bytes).map_err(|error| io_failed(&["checkout"], &path, error))
}

/// Move a worktree's files from the tracked set `old` to the tree `new`:
/// paths tracked before and not after are deleted, every path of `new` is
/// written when it differs; untracked files stay.
fn write_transition(root: &Path, old: &BTreeSet<String>, new: &Tree) -> GitResult<()> {
    for rel in old.iter().filter(|rel| !new.contains_key(*rel)) {
        let path = disk_path(root, rel);
        if path.is_file() {
            std::fs::remove_file(&path).map_err(|error| io_failed(&["checkout"], &path, error))?;
            prune_parents(root, rel);
        }
    }
    for (rel, bytes) in new {
        if read_if_present(root, rel).as_deref() != Some(&**bytes) {
            write_file(root, rel, bytes)?;
        }
    }
    Ok(())
}

// ---- diffs ----

enum Change {
    Modified(String),
    Added(String),
    Deleted(String),
    Renamed { from: String, to: String },
}

impl Change {
    /// The path the change is listed under (a rename: its new path).
    fn path(&self) -> &str {
        match self {
            Change::Modified(path) | Change::Added(path) | Change::Deleted(path) => path,
            Change::Renamed { to, .. } => to,
        }
    }
}

/// The changes from `old` to `new`, with exact renames, in git's order.
fn tree_changes(old: &Tree, new: &Tree) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut deleted: Vec<&String> = old.keys().filter(|path| !new.contains_key(*path)).collect();
    for (path, bytes) in new {
        match old.get(path) {
            Some(before) if before == bytes => {}
            Some(_) => changes.push(Change::Modified(path.clone())),
            None => {
                let rename = (!bytes.is_empty())
                    .then(|| deleted.iter().position(|from| old[*from] == *bytes))
                    .flatten();
                match rename {
                    Some(index) => changes.push(Change::Renamed {
                        from: deleted.remove(index).clone(),
                        to: path.clone(),
                    }),
                    None => changes.push(Change::Added(path.clone())),
                }
            }
        }
    }
    changes.extend(
        deleted
            .into_iter()
            .map(|path| Change::Deleted(path.clone())),
    );
    changes.sort_by(|a, b| a.path().cmp(b.path()));
    changes
}

/// `(added, deleted)` line counts, or `None` for a binary pair.
fn line_counts(old: &[u8], new: &[u8]) -> Option<(usize, usize)> {
    if is_binary(old) || is_binary(new) {
        return None;
    }
    let old = String::from_utf8_lossy(old);
    let new = String::from_utf8_lossy(new);
    let diff = similar::TextDiff::from_lines(old.as_ref(), new.as_ref());
    let mut added = 0;
    let mut deleted = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => deleted += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    Some((added, deleted))
}

/// git's `pprint_rename`: `pfx{old => new}sfx` with the common directory
/// prefix and suffix, or `old => new` when there is none.
fn rename_label(old: &str, new: &str) -> String {
    let a = old.as_bytes();
    let b = new.as_bytes();
    let mut pfx = 0usize;
    let mut index = 0usize;
    while index < a.len() && index < b.len() && a[index] == b[index] {
        if a[index] == b'/' {
            pfx = index + 1;
        }
        index += 1;
    }
    // The suffix scan may step one byte into the prefix to see its slash.
    let floor = pfx as isize - isize::from(pfx > 0);
    let mut sfx = 0usize;
    let mut ia = a.len() as isize;
    let mut ib = b.len() as isize;
    let byte = |bytes: &[u8], at: isize| -> u8 {
        if at as usize == bytes.len() {
            0
        } else {
            bytes[at as usize]
        }
    };
    while floor <= ia && floor <= ib && ia >= 0 && ib >= 0 && byte(a, ia) == byte(b, ib) {
        if byte(a, ia) == b'/' {
            sfx = a.len() - ia as usize;
        }
        ia -= 1;
        ib -= 1;
    }
    let a_mid = a.len().saturating_sub(pfx + sfx);
    let b_mid = b.len().saturating_sub(pfx + sfx);
    let mid_a = &old[pfx..pfx + a_mid];
    let mid_b = &new[pfx..pfx + b_mid];
    if pfx + sfx > 0 {
        format!(
            "{}{{{mid_a} => {mid_b}}}{}",
            &old[..pfx],
            &old[old.len() - sfx..]
        )
    } else {
        format!("{mid_a} => {mid_b}")
    }
}

// ---- the repository model ----

impl Repo {
    fn head_sha(&self, wt: usize) -> Option<String> {
        match &self.worktrees[wt].head {
            Head::Branch(branch) => self.refs.get(&format!("refs/heads/{branch}")).cloned(),
            Head::Detached(sha) => Some(sha.clone()),
        }
    }

    fn tree(&self, sha: &str) -> Tree {
        self.commits[sha].tree.clone()
    }

    fn head_tree(&self, wt: usize) -> Tree {
        self.head_sha(wt)
            .map(|sha| self.tree(&sha))
            .unwrap_or_default()
    }

    /// Head tree paths plus index paths: what a checkout rewrites.
    fn tracked(&self, wt: usize) -> BTreeSet<String> {
        let mut tracked: BTreeSet<String> = self.head_tree(wt).into_keys().collect();
        tracked.extend(self.worktrees[wt].index.keys().cloned());
        tracked
    }

    fn set_head_commit(&mut self, wt: usize, sha: String) {
        let head = self.worktrees[wt].head.clone();
        match head {
            Head::Branch(branch) => {
                self.refs.insert(format!("refs/heads/{branch}"), sha);
            }
            Head::Detached(_) => self.worktrees[wt].head = Head::Detached(sha),
        }
    }

    fn checked_out_in(&self, branch: &str) -> Option<usize> {
        self.worktrees
            .iter()
            .position(|worktree| matches!(&worktree.head, Head::Branch(name) if name == branch))
    }

    fn ignore(&self, wt: usize) -> GitResult<Ignore> {
        let mut ignore = Ignore::default();
        let gitignore = self.worktrees[wt].path.join(".gitignore");
        if let Ok(text) = std::fs::read_to_string(&gitignore) {
            ignore.add(&text, ".gitignore")?;
        }
        let exclude = self.common_dir.join("info").join("exclude");
        if let Ok(text) = std::fs::read_to_string(&exclude) {
            ignore.add(&text, "info/exclude")?;
        }
        Ok(ignore)
    }

    /// Tracked files differ from HEAD in the index or on disk.
    fn tracked_dirty(&self, wt: usize) -> bool {
        let worktree = &self.worktrees[wt];
        if worktree.index != self.head_tree(wt) {
            return true;
        }
        worktree
            .index
            .iter()
            .any(|(rel, bytes)| read_if_present(&worktree.path, rel).as_deref() != Some(&**bytes))
    }

    fn ancestors(&self, sha: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![sha.to_string()];
        while let Some(sha) = stack.pop() {
            if seen.insert(sha.clone()) {
                if let Some(commit) = self.commits.get(&sha) {
                    stack.extend(commit.parents.iter().cloned());
                }
            }
        }
        seen
    }

    /// The design's revision grammar (§3.3 `resolve`).
    fn resolve(&self, wt: usize, rev: &str) -> GitResult<Option<String>> {
        let unsupported_form = rev.is_empty()
            || rev == "@"
            || rev.contains("..")
            || rev.contains('~')
            || rev.contains("@{")
            || rev.contains(':');
        if unsupported_form {
            return Err(unsupported("resolve", format!("revision `{rev}`")));
        }
        let (base, mut rest) = match rev.find('^') {
            Some(index) => (&rev[..index], &rev[index..]),
            None => (rev, ""),
        };
        let valid_name = !base.is_empty()
            && base
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/_.-".contains(&byte));
        if !valid_name {
            return Err(unsupported("resolve", format!("revision `{rev}`")));
        }
        let mut sha = match base {
            "HEAD" => self.head_sha(wt),
            "MERGE_HEAD" => self.worktrees[wt].merge_head.clone(),
            name if name.starts_with("refs/") => self.refs.get(name).cloned(),
            name => match self.refs.get(&format!("refs/heads/{name}")) {
                Some(sha) => Some(sha.clone()),
                None if is_hex(name) && name.len() >= 4 => {
                    let lower = name.to_ascii_lowercase();
                    let matches: Vec<&String> = self
                        .commits
                        .keys()
                        .filter(|sha| sha.starts_with(&lower))
                        .collect();
                    match matches.as_slice() {
                        [] => None,
                        [one] => Some((*one).clone()),
                        _ => {
                            return Err(failed(
                                &["rev-parse", "--verify", rev],
                                128,
                                format!("error: short object ID {name} is ambiguous"),
                            ))
                        }
                    }
                }
                None => None,
            },
        };
        while !rest.is_empty() {
            let Some(after) = rest.strip_prefix('^') else {
                return Err(unsupported("resolve", format!("revision `{rev}`")));
            };
            if let Some(after) = after.strip_prefix("{commit}") {
                rest = after;
                continue;
            }
            if after.starts_with('{') {
                return Err(unsupported("resolve", format!("revision `{rev}`")));
            }
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            let parent = if digits == 0 {
                1
            } else {
                after[..digits].parse::<usize>().unwrap_or(usize::MAX)
            };
            rest = &after[digits..];
            sha = sha.and_then(|sha| {
                if parent == 0 {
                    Some(sha)
                } else {
                    self.commits
                        .get(&sha)
                        .and_then(|commit| commit.parents.get(parent - 1).cloned())
                }
            });
        }
        Ok(sha)
    }

    /// `resolve`, with an unknown revision as `Failed` (`what` is the git
    /// command for the error).
    fn require(&self, wt: usize, rev: &str, what: &[&str]) -> GitResult<String> {
        self.resolve(wt, rev)?.ok_or_else(|| {
            failed(
                what,
                128,
                format!("fatal: ambiguous argument '{rev}': unknown revision or path not in the working tree."),
            )
        })
    }
}

fn new_sha(next_commit: &mut u64) -> (String, u64) {
    *next_commit += 1;
    (format!("fa{:038x}", *next_commit), *next_commit)
}

// ---- operations (synchronous; the trait wraps them) ----

impl FakeState {
    /// The (repo, worktree) indexes owning `root`: the registered worktree
    /// with the longest path prefix of the canonical root.
    fn locate(&self, root: &Path) -> GitResult<(usize, usize)> {
        let root_canonical = canonical(root).ok_or_else(|| not_a_repository(root))?;
        let mut best: Option<(usize, usize, usize)> = None;
        for (r, repo) in self.repos.iter().enumerate() {
            for (w, worktree) in repo.worktrees.iter().enumerate() {
                if root_canonical.starts_with(&worktree.path) {
                    let depth = worktree.path.components().count();
                    if best.is_none_or(|(_, _, best_depth)| depth > best_depth) {
                        best = Some((r, w, depth));
                    }
                }
            }
        }
        best.map(|(r, w, _)| (r, w))
            .ok_or_else(|| not_a_repository(root))
    }

    fn init(&mut self, root: &Path, initial_branch: &str) -> GitResult<()> {
        std::fs::create_dir_all(root).map_err(|error| io_failed(&["init"], root, error))?;
        let main = canonical(root).ok_or_else(|| not_a_repository(root))?;
        if self.repos.iter().any(|repo| repo.main == main) {
            return Ok(());
        }
        let common_dir = main.join(COMMON_DIR);
        let info = common_dir.join("info");
        std::fs::create_dir_all(&info).map_err(|error| io_failed(&["init"], &info, error))?;
        write_tripwire(&main, &main)?;
        self.repos.push(Repo {
            main: main.clone(),
            common_dir,
            commits: BTreeMap::new(),
            refs: BTreeMap::new(),
            worktrees: vec![Worktree {
                path: main,
                head: Head::Branch(initial_branch.to_string()),
                index: Tree::new(),
                merge_head: None,
                conflict_paths: Vec::new(),
            }],
        });
        Ok(())
    }

    fn head(&self, root: &Path) -> GitResult<String> {
        let (r, w) = self.locate(root)?;
        self.repos[r].head_sha(w).ok_or_else(|| {
            failed(
                &["rev-parse", "HEAD"],
                128,
                "fatal: ambiguous argument 'HEAD': unknown revision or path not in the working tree.",
            )
        })
    }

    fn status(&self, root: &Path, untracked: Untracked) -> GitResult<Vec<StatusEntry>> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let worktree = &repo.worktrees[w];
        let ignore = repo.ignore(w)?;
        let walk = walk(&worktree.path, &ignore)?;
        let head = repo.head_tree(w);
        let index = &worktree.index;

        let mut entries = Vec::new();
        let mut paths: BTreeSet<&String> = head.keys().collect();
        paths.extend(index.keys());
        for path in paths {
            if worktree.conflict_paths.contains(path) {
                entries.push(StatusEntry {
                    code: "UU".to_string(),
                    path: path.clone(),
                    orig_path: None,
                });
                continue;
            }
            let in_head = head.get(path);
            let in_index = index.get(path);
            let on_disk = if walk.files.contains_key(path) {
                read_if_present(&worktree.path, path)
            } else {
                None
            };
            let x = match (in_head, in_index) {
                (None, Some(_)) => 'A',
                (Some(_), None) => 'D',
                (Some(a), Some(b)) if a != b => 'M',
                _ => ' ',
            };
            let y = match (in_index, &on_disk) {
                (Some(_), None) => 'D',
                (Some(staged), Some(disk)) if **staged != **disk => 'M',
                _ => ' ',
            };
            if x != ' ' || y != ' ' {
                entries.push(StatusEntry {
                    code: format!("{x}{y}"),
                    path: path.clone(),
                    orig_path: None,
                });
            }
        }

        // Untracked: files on disk not in the index (and not ignored), and
        // nested checkouts; git lists them after the tracked changes.
        let tracked_under = |dir: &str| index.keys().any(|path| under(path, dir));
        let mut candidates: Vec<(String, bool)> = walk
            .files
            .iter()
            .filter(|(path, ignored)| !**ignored && !index.contains_key(*path))
            .map(|(path, _)| (path.clone(), false))
            .collect();
        candidates.extend(
            walk.nested
                .iter()
                .filter(|(dir, ignored)| !**ignored && !tracked_under(dir))
                .map(|(dir, _)| (dir.clone(), true)),
        );
        let mut untracked_paths = BTreeSet::new();
        for (path, is_dir) in candidates {
            let mut shown = if is_dir {
                format!("{path}/")
            } else {
                path.clone()
            };
            if untracked == Untracked::Normal {
                let parts: Vec<&str> = path.split('/').collect();
                for depth in 1..parts.len() {
                    let dir = parts[..depth].join("/");
                    if !tracked_under(&dir) {
                        shown = format!("{dir}/");
                        break;
                    }
                }
            }
            untracked_paths.insert(shown);
        }
        entries.extend(untracked_paths.into_iter().map(|path| StatusEntry {
            code: "??".to_string(),
            path,
            orig_path: None,
        }));
        Ok(entries)
    }

    fn diff(&self, root: &Path, base: &str, tip: &str, args: &[&str]) -> GitResult<(Tree, Tree)> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let base = repo.require(w, base, args)?;
        let tip = repo.require(w, tip, args)?;
        Ok((repo.tree(&base), repo.tree(&tip)))
    }

    fn diff_numstat(&self, root: &Path, base: &str, tip: &str) -> GitResult<String> {
        let (old, new) = self.diff(root, base, tip, &["diff", "--numstat", base, tip])?;
        let mut out = String::new();
        for change in tree_changes(&old, &new) {
            let empty: Arc<[u8]> = Arc::from(Vec::new());
            let (label, before, after) = match &change {
                Change::Modified(path) => (path.clone(), &old[path], &new[path]),
                Change::Added(path) => (path.clone(), &empty, &new[path]),
                Change::Deleted(path) => (path.clone(), &old[path], &empty),
                Change::Renamed { from, to } => (rename_label(from, to), &old[from], &new[to]),
            };
            match line_counts(before, after) {
                Some((added, deleted)) => out.push_str(&format!("{added}\t{deleted}\t{label}\n")),
                None => out.push_str(&format!("-\t-\t{label}\n")),
            }
        }
        Ok(out)
    }

    fn diff_names(&self, root: &Path, base: &str, tip: &str) -> GitResult<Vec<String>> {
        let (old, new) = self.diff(root, base, tip, &["diff", "--name-only", base, tip])?;
        Ok(tree_changes(&old, &new)
            .iter()
            .map(|change| change.path().to_string())
            .collect())
    }

    fn merge_base(&self, root: &Path, a: &str, b: &str) -> GitResult<Option<String>> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let args = ["merge-base", a, b];
        let a = repo.require(w, a, &args)?;
        let b = repo.require(w, b, &args)?;
        let common: BTreeSet<String> = repo
            .ancestors(&a)
            .intersection(&repo.ancestors(&b))
            .cloned()
            .collect();
        let mut best: Vec<&String> = common
            .iter()
            .filter(|candidate| {
                !common
                    .iter()
                    .any(|other| other != *candidate && repo.ancestors(other).contains(*candidate))
            })
            .collect();
        best.sort_by_key(|sha| repo.commits[*sha].seq);
        match best.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some((*one).clone())),
            several => Err(unsupported(
                "merge_base",
                format!("criss-cross history with {} merge bases", several.len()),
            )),
        }
    }

    fn is_ancestor(&self, root: &Path, ancestor: &str, descendant: &str) -> GitResult<bool> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let args = ["merge-base", "--is-ancestor", ancestor, descendant];
        let ancestor = repo.require(w, ancestor, &args)?;
        let descendant = repo.require(w, descendant, &args)?;
        Ok(repo.ancestors(&descendant).contains(&ancestor))
    }

    fn count_commits(&self, root: &Path, from: &str, to: &str) -> GitResult<u64> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let range = format!("{from}..{to}");
        let args = ["rev-list", "--count", range.as_str()];
        let from = repo.require(w, from, &args)?;
        let to = repo.require(w, to, &args)?;
        let excluded = repo.ancestors(&from);
        Ok(repo.ancestors(&to).difference(&excluded).count() as u64)
    }

    fn subject(&self, root: &Path, rev: &str) -> GitResult<String> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let sha = repo.require(w, rev, &["log", "-1", "--format=%s", rev])?;
        Ok(repo.commits[&sha]
            .message
            .lines()
            .next()
            .unwrap_or("")
            .to_string())
    }

    fn worktrees(&self, root: &Path) -> GitResult<Vec<WorktreeEntry>> {
        let (r, _) = self.locate(root)?;
        let repo = &self.repos[r];
        let entry = |w: usize| {
            let worktree = &repo.worktrees[w];
            WorktreeEntry {
                path: worktree.path.clone(),
                head: Some(repo.head_sha(w).unwrap_or_else(|| "0".repeat(40))),
                branch: match &worktree.head {
                    Head::Branch(branch) => Some(branch.clone()),
                    Head::Detached(_) => None,
                },
                prunable: w > 0 && !worktree.path.exists(),
            }
        };
        let mut linked: Vec<usize> = (1..repo.worktrees.len()).collect();
        linked.sort_by(|a, b| repo.worktrees[*a].path.cmp(&repo.worktrees[*b].path));
        Ok(std::iter::once(0).chain(linked).map(entry).collect())
    }

    fn stage(&mut self, root: &Path, paths: &[&str]) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let repo = &mut self.repos[r];
        let ignore = repo.ignore(w)?;
        let worktree = &mut repo.worktrees[w];
        if !worktree.conflict_paths.is_empty() {
            return Err(unsupported("stage", "staging during a merge conflict"));
        }
        let walk = walk(&worktree.path, &ignore)?;
        let specs: Vec<&str> = if paths.is_empty() {
            vec![""]
        } else {
            paths.iter().map(|path| pathspec(path)).collect()
        };
        let mut args = vec!["add", "--"];
        args.extend_from_slice(paths);
        // Real `git add` is all-or-nothing: one unmatched pathspec fails the
        // whole call and leaves the index exactly as it was.
        let mut index = worktree.index.clone();
        for spec in specs {
            let on_disk: Vec<(&String, bool)> = walk
                .files
                .iter()
                .filter(|(path, _)| under(path, spec))
                .map(|(path, ignored)| (path, *ignored))
                .collect();
            let gone: Vec<String> = index
                .keys()
                .filter(|path| under(path, spec) && !walk.files.contains_key(*path))
                .cloned()
                .collect();
            if walk.files.get(spec) == Some(&true) && !index.contains_key(spec) {
                return Err(failed(
                    &args,
                    1,
                    format!(
                        "The following paths are ignored by one of your .gitignore files:\n{spec}"
                    ),
                ));
            }
            if on_disk.is_empty() && gone.is_empty() && !spec.is_empty() {
                return Err(failed(
                    &args,
                    128,
                    format!("fatal: pathspec '{spec}' did not match any files"),
                ));
            }
            for (path, ignored) in on_disk {
                if !ignored || index.contains_key(path) {
                    let bytes = read_file(&worktree.path, path)?;
                    index.insert(path.clone(), bytes);
                }
            }
            for path in gone {
                index.remove(&path);
            }
        }
        worktree.index = index;
        Ok(())
    }

    fn unstage(&mut self, root: &Path, paths: &[&str]) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let repo = &mut self.repos[r];
        let head = repo.head_tree(w);
        let worktree = &mut repo.worktrees[w];
        let specs: Vec<&str> = if paths.is_empty() {
            vec![""]
        } else {
            paths.iter().map(|path| pathspec(path)).collect()
        };
        for spec in specs {
            let mut touched: BTreeSet<String> = worktree
                .index
                .keys()
                .filter(|path| under(path, spec))
                .cloned()
                .collect();
            touched.extend(head.keys().filter(|path| under(path, spec)).cloned());
            for path in touched {
                match head.get(&path) {
                    Some(bytes) => worktree.index.insert(path, bytes.clone()),
                    None => worktree.index.remove(&path),
                };
            }
        }
        Ok(())
    }

    /// Record a commit of `tree` on top of the worktree's HEAD and move HEAD
    /// to it; returns the new sha.
    fn record_commit(&mut self, r: usize, w: usize, tree: Tree, message: &str) -> String {
        let parent = self.repos[r].head_sha(w);
        let (sha, seq) = new_sha(&mut self.next_commit);
        let repo = &mut self.repos[r];
        repo.commits.insert(
            sha.clone(),
            Commit {
                parents: parent.into_iter().collect(),
                tree,
                message: message.to_string(),
                seq,
            },
        );
        repo.set_head_commit(w, sha.clone());
        sha
    }

    fn commit(&mut self, root: &Path, message: &str) -> GitResult<String> {
        let (r, w) = self.locate(root)?;
        if self.repos[r].worktrees[w].merge_head.is_some() {
            return Err(unsupported("commit", "committing during a merge conflict"));
        }
        let tree = self.repos[r].worktrees[w].index.clone();
        if tree == self.repos[r].head_tree(w) {
            return Err(GitError::Failed {
                args: vec!["commit".into(), "-m".into(), message.to_string()],
                code: Some(1),
                stderr: String::new(),
                stdout: "nothing to commit, working tree clean".to_string(),
            });
        }
        Ok(self.record_commit(r, w, tree, message))
    }

    /// `git commit -m <message> -- <paths>`: commit the working-tree state of
    /// exactly `paths`, leaving every other staged change staged. All or
    /// nothing: a failure leaves the index and HEAD untouched.
    fn commit_paths(&mut self, root: &Path, message: &str, paths: &[&str]) -> GitResult<String> {
        let (r, w) = self.locate(root)?;
        if paths.is_empty() {
            return Err(GitError::Failed {
                args: vec![
                    "commit".to_string(),
                    "-m".to_string(),
                    message.to_string(),
                    "--".to_string(),
                ],
                code: None,
                stderr: "no paths to commit".to_string(),
                stdout: String::new(),
            });
        }
        let mut args = vec!["commit", "-m", message, "--"];
        args.extend_from_slice(paths);
        let (head_tree, index, tree) = {
            let repo = &self.repos[r];
            if repo.worktrees[w].merge_head.is_some() {
                return Err(failed(
                    &args,
                    128,
                    "fatal: cannot do a partial commit during a merge.",
                ));
            }
            let ignore = repo.ignore(w)?;
            let worktree = &repo.worktrees[w];
            let walk = walk(&worktree.path, &ignore)?;
            let head_tree = repo.head_tree(w);
            let mut index = worktree.index.clone();
            let mut tree = head_tree.clone();
            for spec in paths.iter().map(|path| pathspec(path)) {
                let mut matched: BTreeSet<String> = index
                    .keys()
                    .filter(|path| under(path, spec))
                    .cloned()
                    .collect();
                matched.extend(head_tree.keys().filter(|path| under(path, spec)).cloned());
                if matched.is_empty() {
                    return Err(failed(
                        &args,
                        1,
                        format!("error: pathspec '{spec}' did not match any file(s) known to git"),
                    ));
                }
                for path in matched {
                    if walk.files.contains_key(&path) {
                        let bytes = read_file(&worktree.path, &path)?;
                        index.insert(path.clone(), bytes.clone());
                        tree.insert(path, bytes);
                    } else {
                        index.remove(&path);
                        tree.remove(&path);
                    }
                }
            }
            (head_tree, index, tree)
        };
        if tree == head_tree {
            return Err(GitError::Failed {
                args: args.iter().map(|arg| (*arg).to_string()).collect(),
                code: Some(1),
                stderr: String::new(),
                stdout: "nothing to commit, working tree clean".to_string(),
            });
        }
        self.repos[r].worktrees[w].index = index;
        Ok(self.record_commit(r, w, tree, message))
    }

    fn merge_no_ff(&mut self, root: &Path, rev: &str, message: &str) -> GitResult<MergeOutcome> {
        let (r, w) = self.locate(root)?;
        let args = ["merge", "--no-ff", "--no-edit", rev, "-m", message];
        {
            let repo = &self.repos[r];
            if repo.worktrees[w].merge_head.is_some() {
                return Err(failed(
                    &args,
                    128,
                    "fatal: You have not concluded your merge (MERGE_HEAD exists).",
                ));
            }
            if repo.tracked_dirty(w) {
                return Err(unsupported(
                    "merge_no_ff",
                    "merging with dirty tracked files",
                ));
            }
        }
        let repo = &self.repos[r];
        let Some(head) = repo.head_sha(w) else {
            return Err(unsupported("merge_no_ff", "merging into an unborn branch"));
        };
        let theirs = repo.resolve(w, rev)?.ok_or_else(|| {
            failed(
                &args,
                1,
                format!("merge: {rev} - not something we can merge"),
            )
        })?;
        if repo.ancestors(&head).contains(&theirs) {
            return Ok(MergeOutcome::Merged { head });
        }
        let base = self
            .merge_base(root, &head, &theirs)?
            .ok_or_else(|| failed(&args, 128, "fatal: refusing to merge unrelated histories"))?;
        let repo = &self.repos[r];
        let base_tree = repo.tree(&base);
        let ours = repo.tree(&head);
        let other = repo.tree(&theirs);
        let mut paths: BTreeSet<&String> = base_tree.keys().collect();
        paths.extend(ours.keys());
        paths.extend(other.keys());
        let mut merged = Tree::new();
        let mut conflicts = Vec::new();
        for path in paths {
            let (b, u, t) = (base_tree.get(path), ours.get(path), other.get(path));
            let pick = if u == t {
                u
            } else if u == b {
                t
            } else if t == b {
                u
            } else {
                conflicts.push(path.clone());
                continue;
            };
            if let Some(bytes) = pick {
                merged.insert(path.clone(), bytes.clone());
            }
        }
        if !conflicts.is_empty() {
            let worktree = &mut self.repos[r].worktrees[w];
            worktree.merge_head = Some(theirs);
            worktree.conflict_paths = conflicts.clone();
            return Ok(MergeOutcome::Conflict { paths: conflicts });
        }
        let old: BTreeSet<String> = ours.keys().cloned().collect();
        let (sha, seq) = new_sha(&mut self.next_commit);
        let repo = &mut self.repos[r];
        write_transition(&repo.worktrees[w].path, &old, &merged)?;
        repo.commits.insert(
            sha.clone(),
            Commit {
                parents: vec![head, theirs],
                tree: merged.clone(),
                message: message.to_string(),
                seq,
            },
        );
        repo.worktrees[w].index = merged;
        repo.set_head_commit(w, sha.clone());
        Ok(MergeOutcome::Merged { head: sha })
    }

    /// Move HEAD (branch ref or detached) of a worktree to `target`, rewriting
    /// tracked files and the index; `op` names the caller for `Unsupported`.
    fn move_head(&mut self, r: usize, w: usize, target: &str, op: &'static str) -> GitResult<()> {
        let repo = &mut self.repos[r];
        if repo.head_sha(w).as_deref() != Some(target) {
            if repo.tracked_dirty(w) {
                return Err(unsupported(op, "moving HEAD with dirty tracked files"));
            }
            let old = repo.tracked(w);
            let tree = repo.tree(target);
            write_transition(&repo.worktrees[w].path, &old, &tree)?;
            repo.worktrees[w].index = tree;
        }
        Ok(())
    }

    fn merge_ff_only(&mut self, root: &Path, rev: &str) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let args = ["merge", "--ff-only", rev];
        let repo = &self.repos[r];
        let target = repo.require(w, rev, &args)?;
        if let Some(head) = repo.head_sha(w) {
            if !repo.ancestors(&target).contains(&head) {
                return Err(failed(
                    &args,
                    128,
                    "fatal: Not possible to fast-forward, aborting.",
                ));
            }
        }
        self.move_head(r, w, &target, "merge_ff_only")?;
        self.repos[r].set_head_commit(w, target);
        Ok(())
    }

    fn end_merge(&mut self, root: &Path, args: &[&str]) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let worktree = &mut self.repos[r].worktrees[w];
        if worktree.merge_head.is_none() {
            return Err(failed(
                args,
                128,
                "fatal: There is no merge to abort (MERGE_HEAD missing).",
            ));
        }
        worktree.merge_head = None;
        worktree.conflict_paths.clear();
        Ok(())
    }

    /// `reset --merge`: ends a merge in progress like `merge --abort`; with
    /// no merge in progress it succeeds as git does. The fake models that
    /// idle case only without staged changes (git would reset them).
    fn reset_merge(&mut self, root: &Path) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        if repo.worktrees[w].merge_head.is_some() {
            return self.end_merge(root, &["reset", "--merge"]);
        }
        if repo.worktrees[w].index != repo.head_tree(w) {
            return Err(unsupported(
                "reset_merge",
                "reset --merge with staged changes and no merge in progress",
            ));
        }
        Ok(())
    }

    fn reset_hard(&mut self, root: &Path, rev: Option<&str>) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let rev_text = rev.unwrap_or("HEAD");
        let args = ["reset", "--hard", rev_text];
        let repo = &mut self.repos[r];
        let target = repo.require(w, rev_text, &args)?;
        let old = repo.tracked(w);
        let tree = repo.tree(&target);
        write_transition(&repo.worktrees[w].path, &old, &tree)?;
        let worktree = &mut repo.worktrees[w];
        worktree.index = tree;
        worktree.merge_head = None;
        worktree.conflict_paths.clear();
        repo.set_head_commit(w, target);
        Ok(())
    }

    fn clean(&mut self, root: &Path, mode: Clean<'_>) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let ignore = repo.ignore(w)?;
        let mut excludes = Ignore::default();
        for pattern in mode.excludes {
            excludes.add_pattern(pattern, "clean -e")?;
        }
        let worktree = &repo.worktrees[w];
        let walk = walk(&worktree.path, &ignore)?;
        let index = &worktree.index;
        let keep_ignored = |ignored: bool| ignored && !mode.ignored;
        for (path, ignored) in &walk.files {
            if index.contains_key(path)
                || excludes.is_ignored(path, false)
                || keep_ignored(*ignored)
            {
                continue;
            }
            let file = disk_path(&worktree.path, path);
            std::fs::remove_file(&file).map_err(|error| io_failed(&["clean"], &file, error))?;
        }
        for (dir, ignored) in &walk.nested {
            if index.keys().any(|path| under(path, dir))
                || excludes.is_ignored(dir, true)
                || keep_ignored(*ignored)
            {
                continue;
            }
            let nested = disk_path(&worktree.path, dir);
            std::fs::remove_dir_all(&nested)
                .map_err(|error| io_failed(&["clean"], &nested, error))?;
        }
        for dir in walk.dirs.iter().rev() {
            if excludes.is_ignored(dir, true) || keep_ignored(ignore.is_ignored(dir, true)) {
                continue;
            }
            // Fails (and is skipped) while the directory still holds anything.
            let _ = std::fs::remove_dir(disk_path(&worktree.path, dir));
        }
        Ok(())
    }

    fn switch_detach(&mut self, root: &Path, rev: Option<&str>) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let rev_text = rev.unwrap_or("HEAD");
        let target = self.repos[r].require(w, rev_text, &["switch", "--detach", rev_text])?;
        self.move_head(r, w, &target, "switch_detach")?;
        self.repos[r].worktrees[w].head = Head::Detached(target);
        Ok(())
    }

    fn switch_create(&mut self, root: &Path, branch: &str) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let repo = &mut self.repos[r];
        let name = format!("refs/heads/{branch}");
        if repo.refs.contains_key(&name) {
            return Err(failed(
                &["switch", "-c", branch],
                128,
                format!("fatal: a branch named '{branch}' already exists"),
            ));
        }
        if let Some(sha) = repo.head_sha(w) {
            repo.refs.insert(name, sha);
        }
        repo.worktrees[w].head = Head::Branch(branch.to_string());
        Ok(())
    }

    fn checkout_branch(
        &mut self,
        root: &Path,
        branch: &str,
        rev: Option<&str>,
        op: &'static str,
    ) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let args = ["checkout", "-B", branch];
        let repo = &self.repos[r];
        let target = match rev {
            Some(rev) => repo.require(w, rev, &args)?,
            None => match repo.refs.get(&format!("refs/heads/{branch}")) {
                Some(sha) if op == "checkout_branch" || op == "switch_branch" => sha.clone(),
                _ => repo.require(w, "HEAD", &args)?,
            },
        };
        if let Some(other) = repo.checked_out_in(branch) {
            if other != w {
                return Err(failed(
                    &args,
                    128,
                    format!(
                        "fatal: '{branch}' is already used by worktree at '{}'",
                        repo.worktrees[other].path.display()
                    ),
                ));
            }
        }
        self.move_head(r, w, &target, op)?;
        let repo = &mut self.repos[r];
        repo.refs.insert(format!("refs/heads/{branch}"), target);
        repo.worktrees[w].head = Head::Branch(branch.to_string());
        Ok(())
    }

    /// `switch <branch>` onto an existing branch, which keeps its commit.
    fn switch_branch(&mut self, root: &Path, branch: &str) -> GitResult<()> {
        let (r, _) = self.locate(root)?;
        if !self.repos[r]
            .refs
            .contains_key(&format!("refs/heads/{branch}"))
        {
            return Err(failed(
                &["switch", "--quiet", branch],
                128,
                format!("fatal: invalid reference: {branch}"),
            ));
        }
        self.checkout_branch(root, branch, None, "switch_branch")
    }

    /// `reset --keep <rev>`: HEAD (its branch, or the detached HEAD) moves to
    /// `rev` and the tracked files follow. The fake models it only without
    /// dirty tracked files (git keeps those it does not have to touch).
    fn reset_keep(&mut self, root: &Path, rev: &str) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let args = ["reset", "--quiet", "--keep", rev];
        let target = self.repos[r].require(w, rev, &args)?;
        self.move_head(r, w, &target, "reset_keep")?;
        self.repos[r].set_head_commit(w, target);
        Ok(())
    }

    fn branch_delete(&mut self, root: &Path, branch: &str, force: bool) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let args = ["branch", if force { "-D" } else { "-d" }, branch];
        let repo = &mut self.repos[r];
        let name = format!("refs/heads/{branch}");
        let Some(sha) = repo.refs.get(&name).cloned() else {
            return Err(failed(
                &args,
                1,
                format!("error: branch '{branch}' not found"),
            ));
        };
        if repo.checked_out_in(branch).is_some() {
            return Err(failed(
                &args,
                1,
                format!("error: cannot delete branch '{branch}' used by worktree"),
            ));
        }
        if !force {
            let merged = repo
                .head_sha(w)
                .is_some_and(|head| repo.ancestors(&head).contains(&sha));
            if !merged {
                return Err(failed(
                    &args,
                    1,
                    format!("error: the branch '{branch}' is not fully merged"),
                ));
            }
        }
        repo.refs.remove(&name);
        Ok(())
    }

    fn check_old(repo: &Repo, name: &str, old: Option<&str>, args: &[&str]) -> GitResult<()> {
        if let Some(old) = old {
            if repo.refs.get(name).map(String::as_str) != Some(old) {
                return Err(failed(
                    args,
                    128,
                    format!(
                        "fatal: cannot lock ref '{name}': is at another value than expected {old}"
                    ),
                ));
            }
        }
        Ok(())
    }

    fn update_ref(
        &mut self,
        root: &Path,
        name: &str,
        sha: &str,
        old: Option<&str>,
    ) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        if !name.starts_with("refs/") {
            return Err(unsupported(
                "update_ref",
                format!("ref name `{name}` outside refs/"),
            ));
        }
        let mut args = vec!["update-ref", name, sha];
        args.extend(old);
        let repo = &mut self.repos[r];
        let target = repo.require(w, sha, &args)?;
        Self::check_old(repo, name, old, &args)?;
        repo.refs.insert(name.to_string(), target);
        Ok(())
    }

    fn delete_ref(&mut self, root: &Path, name: &str, old: Option<&str>) -> GitResult<()> {
        let (r, _) = self.locate(root)?;
        let mut args = vec!["update-ref", "-d", name];
        args.extend(old);
        let repo = &mut self.repos[r];
        Self::check_old(repo, name, old, &args)?;
        repo.refs.remove(name);
        Ok(())
    }

    fn worktree_add(
        &mut self,
        root: &Path,
        path: &Path,
        new_branch: Option<&str>,
        base: &str,
    ) -> GitResult<()> {
        let (r, w) = self.locate(root)?;
        let path_text = path.to_string_lossy().into_owned();
        let args: Vec<&str> = match new_branch {
            Some(branch) => vec!["worktree", "add", "-b", branch, &path_text, base],
            None => vec!["worktree", "add", "--detach", &path_text, base],
        };
        let repo = &self.repos[r];
        let target = repo.require(w, base, &args)?;
        let occupied = std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some());
        if occupied || path.is_file() {
            return Err(failed(
                &args,
                128,
                format!("fatal: '{path_text}' already exists"),
            ));
        }
        let normalized_path = normalized(path);
        if repo
            .worktrees
            .iter()
            .any(|worktree| worktree.path == normalized_path)
        {
            return Err(failed(
                &args,
                128,
                format!("fatal: '{path_text}' is a missing but already registered worktree"),
            ));
        }
        if let Some(branch) = new_branch {
            if repo.refs.contains_key(&format!("refs/heads/{branch}")) {
                return Err(failed(
                    &args,
                    128,
                    format!("fatal: a branch named '{branch}' already exists"),
                ));
            }
        }
        std::fs::create_dir_all(path).map_err(|error| io_failed(&args, path, error))?;
        let checkout = canonical(path).ok_or_else(|| not_a_repository(path))?;
        let main = repo.main.clone();
        write_tripwire(&checkout, &main)?;
        let tree = repo.tree(&target);
        write_transition(&checkout, &BTreeSet::new(), &tree)?;
        let repo = &mut self.repos[r];
        let head = match new_branch {
            Some(branch) => {
                repo.refs.insert(format!("refs/heads/{branch}"), target);
                Head::Branch(branch.to_string())
            }
            None => Head::Detached(target),
        };
        repo.worktrees.push(Worktree {
            path: checkout,
            head,
            index: tree,
            merge_head: None,
            conflict_paths: Vec::new(),
        });
        Ok(())
    }

    fn worktree_remove(&mut self, root: &Path, path: &Path) -> GitResult<()> {
        let (r, _) = self.locate(root)?;
        let path_text = path.to_string_lossy().into_owned();
        let args = ["worktree", "remove", "--force", path_text.as_str()];
        let target = normalized(path);
        let repo = &mut self.repos[r];
        let Some(index) = repo
            .worktrees
            .iter()
            .position(|worktree| worktree.path == target)
        else {
            return Err(failed(
                &args,
                128,
                format!("fatal: '{path_text}' is not a working tree"),
            ));
        };
        if index == 0 {
            return Err(failed(
                &args,
                128,
                format!("fatal: '{path_text}' is a main working tree"),
            ));
        }
        if target.exists() {
            std::fs::remove_dir_all(&target).map_err(|error| io_failed(&args, &target, error))?;
        }
        repo.worktrees.remove(index);
        Ok(())
    }

    fn worktree_prune(&mut self, root: &Path) -> GitResult<()> {
        let (r, _) = self.locate(root)?;
        let repo = &mut self.repos[r];
        let mut index = 0;
        repo.worktrees.retain(|worktree| {
            index += 1;
            index == 1 || worktree.path.exists()
        });
        Ok(())
    }

    /// `show <rev>:<path>`: the file's bytes at `rev`. A revision or path
    /// that does not exist is git's exit 128 as a `Failed` error: an
    /// `ExitStatus` cannot be built platform-neutrally, so the fake reports
    /// the failure the way its typed calls do.
    fn show_blob(&self, root: &Path, args: &[&str]) -> GitResult<Output> {
        let (r, w) = self.locate(root)?;
        let repo = &self.repos[r];
        let (rev, path) = args[1].split_once(':').unwrap_or((args[1], ""));
        let Some(sha) = repo.resolve(w, rev)? else {
            return Err(failed(args, 128, format!("fatal: invalid object name '{rev}'.")));
        };
        match repo.commits[&sha].tree.get(path) {
            Some(bytes) => Ok(Output {
                status: ExitStatus::default(),
                stdout: bytes.to_vec(),
                stderr: Vec::new(),
            }),
            None => Err(failed(
                args,
                128,
                format!("fatal: path '{path}' does not exist in '{rev}'"),
            )),
        }
    }

    fn run(&self, args: &[&str]) -> GitResult<Output> {
        self.stubs
            .iter()
            .find(|(prefix, _)| {
                prefix.len() <= args.len() && prefix.iter().zip(args).all(|(a, b)| a == b)
            })
            .map(|(_, output)| output.clone())
            .ok_or_else(|| unsupported("run", args.join(" ")))
    }
}

/// `git worktree list --porcelain -z` for `entries`: NUL-ended attribute
/// lines, an empty one ending each record.
fn porcelain_worktrees(entries: &[WorktreeEntry]) -> Vec<u8> {
    let mut out = String::new();
    for entry in entries {
        out.push_str(&format!("worktree {}\0", entry.path.display()));
        if let Some(head) = &entry.head {
            out.push_str(&format!("HEAD {head}\0"));
        }
        match &entry.branch {
            Some(branch) => out.push_str(&format!("branch refs/heads/{branch}\0")),
            None => out.push_str("detached\0"),
        }
        if entry.prunable {
            out.push_str("prunable\0");
        }
        out.push('\0');
    }
    out.into_bytes()
}

/// The tripwire `.git` file: points at a path that never exists, so a real
/// `git` started in a fake checkout fails instead of walking up.
fn write_tripwire(checkout: &Path, main: &Path) -> GitResult<()> {
    let target = main.join(COMMON_DIR).join("not-a-repository");
    let file = checkout.join(".git");
    std::fs::write(&file, format!("gitdir: {}\n", target.display()))
        .map_err(|error| io_failed(&["init"], &file, error))
}

// ---- public API ----

impl FakeGit {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(FakeGit {
            state: Mutex::new(FakeState::default()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A typed call: record it, honour an injected failure, run `body`.
    fn call<T>(
        &self,
        op: &'static str,
        root: &Path,
        body: impl FnOnce(&mut FakeState) -> GitResult<T>,
    ) -> GitResult<T> {
        let mut state = self.lock();
        let key = normalized(root);
        state.calls.push((op, key.clone()));
        let mut due = Vec::new();
        let mut index = 0;
        while index < state.hooks.len() {
            let hook = &mut state.hooks[index];
            if hook.op == op && hook.root == key {
                if hook.remaining <= 1 {
                    due.push(state.hooks.remove(index));
                    continue;
                }
                hook.remaining -= 1;
            }
            index += 1;
        }
        for hook in due {
            (hook.change)(&mut state);
        }
        if let Some(position) = state
            .failures
            .iter()
            .position(|(name, path, _)| *name == op && *path == key)
        {
            return Err(state.failures.remove(position).2);
        }
        body(&mut state)
    }

    /// `init` + write `files` + stage all + commit `message`; returns the sha.
    pub(crate) fn seed(
        &self,
        root: &Path,
        branch: &str,
        message: &str,
        files: &[(&str, &str)],
    ) -> String {
        let mut state = self.lock();
        state.init(root, branch).expect("fake init");
        for (path, contents) in files {
            write_file(root, path, contents.as_bytes()).expect("write seed file");
        }
        state.stage(root, &[]).expect("fake stage");
        state.commit(root, message).expect("fake commit")
    }

    /// Write `files` (creating directories) into `checkout`, stage exactly
    /// them, commit; returns the sha. Replaces `run_git add` + `run_git commit`.
    pub(crate) fn commit_files(
        &self,
        checkout: &Path,
        message: &str,
        files: &[(&str, &str)],
    ) -> String {
        let mut state = self.lock();
        for (path, contents) in files {
            write_file(checkout, path, contents.as_bytes()).expect("write file");
        }
        let paths: Vec<&str> = files.iter().map(|(path, _)| *path).collect();
        state.stage(checkout, &paths).expect("fake stage");
        state.commit(checkout, message).expect("fake commit")
    }

    /// Delete `paths` in `checkout`, stage, commit; returns the sha.
    pub(crate) fn commit_removals(&self, checkout: &Path, message: &str, paths: &[&str]) -> String {
        let mut state = self.lock();
        for path in paths {
            let file = disk_path(checkout, path);
            std::fs::remove_file(&file).expect("remove file");
        }
        state.stage(checkout, paths).expect("fake stage");
        state.commit(checkout, message).expect("fake commit")
    }

    /// `switch -c` without the async API.
    pub(crate) fn create_branch(&self, root: &Path, branch: &str) {
        self.lock()
            .switch_create(root, branch)
            .expect("fake switch -c");
    }

    /// `switch <existing>` without the async API.
    pub(crate) fn checkout_branch(&self, root: &Path, branch: &str) {
        let mut state = self.lock();
        let (r, _) = state.locate(root).expect("fake checkout");
        assert!(
            state.repos[r]
                .refs
                .contains_key(&format!("refs/heads/{branch}")),
            "fake checkout: no branch {branch}"
        );
        state
            .checkout_branch(root, branch, None, "checkout_branch")
            .expect("fake switch");
    }

    /// Synchronous `head`.
    pub(crate) fn tip(&self, root: &Path) -> String {
        self.lock().head(root).expect("fake head")
    }

    /// Synchronous `status --porcelain -uall` text, one `XY path` line each.
    pub(crate) fn status_text(&self, root: &Path) -> String {
        self.lock()
            .status(root, Untracked::All)
            .expect("fake status")
            .iter()
            .map(|entry| format!("{}\n", entry.line()))
            .collect()
    }

    /// The next `op` call under `root` fails with `error` (e.g. an
    /// `index.lock` failure, without racing a real git).
    pub(crate) fn fail_next(&self, op: &'static str, root: &Path, error: GitError) {
        self.lock().failures.push((op, normalized(root), error));
    }

    /// Answer `run(args…)` calls whose args start with `prefix`.
    pub(crate) fn stub_run(&self, prefix: &[&str], stdout: &str) {
        let output = Output {
            status: ExitStatus::default(),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        };
        self.lock().stubs.push((
            prefix.iter().map(|arg| (*arg).to_string()).collect(),
            output,
        ));
    }

    /// Run `change` just before the `nth` (1-based) call of `op` under `root`
    /// from now on answers.
    fn before_call(
        &self,
        op: &'static str,
        root: &Path,
        nth: usize,
        change: impl FnOnce(&mut FakeState) + Send + 'static,
    ) {
        self.lock().hooks.push(Hook {
            op,
            root: normalized(root),
            remaining: nth.max(1),
            change: Box::new(change),
        });
    }

    /// Commit `files` on `checkout`'s current branch (as [`Self::commit_files`]
    /// does) just before the `nth` call of `op` under `checkout` answers: a
    /// commit landing between two reads, e.g. while a check command runs.
    pub(crate) fn commit_files_before(
        &self,
        op: &'static str,
        nth: usize,
        checkout: &Path,
        message: &str,
        files: &[(&str, &str)],
    ) {
        let root = checkout.to_path_buf();
        let message = message.to_string();
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(path, contents)| ((*path).to_string(), (*contents).to_string()))
            .collect();
        self.before_call(op, checkout, nth, move |state| {
            for (path, contents) in &files {
                write_file(&root, path, contents.as_bytes()).expect("write file");
            }
            let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
            state.stage(&root, &paths).expect("fake stage");
            state.commit(&root, &message).expect("fake commit");
        });
    }

    /// Delete the repo-relative `paths` from `checkout`'s disk just before
    /// the `nth` call of `op` under `checkout` answers: a background writer
    /// renaming its temp file away between two calls.
    pub(crate) fn remove_files_before(
        &self,
        op: &'static str,
        nth: usize,
        checkout: &Path,
        paths: &[&str],
    ) {
        let root = checkout.to_path_buf();
        let paths: Vec<String> = paths.iter().map(|path| (*path).to_string()).collect();
        self.before_call(op, checkout, nth, move |_state| {
            for path in &paths {
                std::fs::remove_file(disk_path(&root, path)).expect("remove file");
            }
        });
    }

    /// Switch `root` to the existing `branch` just before the `nth` call of
    /// `op` under `root` answers: a command moving the checkout mid-run.
    pub(crate) fn checkout_branch_before(
        &self,
        op: &'static str,
        nth: usize,
        root: &Path,
        branch: &str,
    ) {
        let checkout = root.to_path_buf();
        let branch = branch.to_string();
        self.before_call(op, root, nth, move |state| {
            state
                .switch_branch(&checkout, &branch)
                .expect("fake switch");
        });
    }

    /// The recorded calls of `op`.
    pub(crate) fn calls_to(&self, op: &str) -> Vec<PathBuf> {
        self.lock()
            .calls
            .iter()
            .filter(|(name, _)| *name == op)
            .map(|(_, root)| root.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl Git for FakeGit {
    async fn init(&self, root: &Path, initial_branch: &str) -> GitResult<()> {
        self.call("init", root, |state| state.init(root, initial_branch))
    }

    async fn common_dir(&self, root: &Path) -> GitResult<PathBuf> {
        self.call("common_dir", root, |state| {
            let (r, _) = state.locate(root)?;
            Ok(state.repos[r].common_dir.clone())
        })
    }

    async fn top_level(&self, root: &Path) -> GitResult<PathBuf> {
        self.call("top_level", root, |state| {
            let (r, w) = state.locate(root)?;
            Ok(state.repos[r].worktrees[w].path.clone())
        })
    }

    async fn head(&self, root: &Path) -> GitResult<String> {
        self.call("head", root, |state| state.head(root))
    }

    async fn resolve(&self, root: &Path, rev: &str) -> GitResult<Option<String>> {
        self.call("resolve", root, |state| {
            let (r, w) = state.locate(root)?;
            state.repos[r].resolve(w, rev)
        })
    }

    /// Known difference: on an unborn repository (no commit yet) real
    /// `git rev-parse --abbrev-ref HEAD` fails, while the fake returns the
    /// unborn branch's name. No contract or current caller depends on it.
    async fn current_branch(&self, root: &Path) -> GitResult<Option<String>> {
        self.call("current_branch", root, |state| {
            let (r, w) = state.locate(root)?;
            Ok(match &state.repos[r].worktrees[w].head {
                Head::Branch(branch) => Some(branch.clone()),
                Head::Detached(_) => None,
            })
        })
    }

    async fn merge_in_progress(&self, root: &Path) -> GitResult<bool> {
        self.call("merge_in_progress", root, |state| {
            let (r, w) = state.locate(root)?;
            Ok(state.repos[r].worktrees[w].merge_head.is_some())
        })
    }

    async fn status(&self, root: &Path, untracked: Untracked) -> GitResult<Vec<StatusEntry>> {
        self.call("status", root, |state| state.status(root, untracked))
    }

    async fn diff_numstat(&self, root: &Path, base: &str, tip: &str) -> GitResult<String> {
        self.call("diff_numstat", root, |state| {
            state.diff_numstat(root, base, tip)
        })
    }

    async fn diff_names(&self, root: &Path, base: &str, tip: &str) -> GitResult<Vec<String>> {
        self.call("diff_names", root, |state| {
            state.diff_names(root, base, tip)
        })
    }

    async fn merge_base(&self, root: &Path, a: &str, b: &str) -> GitResult<Option<String>> {
        self.call("merge_base", root, |state| state.merge_base(root, a, b))
    }

    async fn is_ancestor(&self, root: &Path, ancestor: &str, descendant: &str) -> GitResult<bool> {
        self.call("is_ancestor", root, |state| {
            state.is_ancestor(root, ancestor, descendant)
        })
    }

    async fn count_commits(&self, root: &Path, from: &str, to: &str) -> GitResult<u64> {
        self.call("count_commits", root, |state| {
            state.count_commits(root, from, to)
        })
    }

    async fn subject(&self, root: &Path, rev: &str) -> GitResult<String> {
        self.call("subject", root, |state| state.subject(root, rev))
    }

    async fn refs(&self, root: &Path, prefix: &str) -> GitResult<Vec<(String, String)>> {
        self.call("refs", root, |state| {
            let (r, _) = state.locate(root)?;
            Ok(state.repos[r]
                .refs
                .iter()
                .filter(|(name, _)| name.starts_with(prefix))
                .map(|(name, sha)| (name.clone(), sha.clone()))
                .collect())
        })
    }

    async fn worktrees(&self, root: &Path) -> GitResult<Vec<WorktreeEntry>> {
        self.call("worktrees", root, |state| state.worktrees(root))
    }

    async fn stage(&self, root: &Path, paths: &[&str]) -> GitResult<()> {
        self.call("stage", root, |state| state.stage(root, paths))
    }

    async fn unstage(&self, root: &Path, paths: &[&str]) -> GitResult<()> {
        self.call("unstage", root, |state| state.unstage(root, paths))
    }

    async fn commit(&self, root: &Path, message: &str) -> GitResult<String> {
        self.call("commit", root, |state| state.commit(root, message))
    }

    async fn commit_paths(&self, root: &Path, message: &str, paths: &[&str]) -> GitResult<String> {
        self.call("commit_paths", root, |state| {
            state.commit_paths(root, message, paths)
        })
    }

    async fn merge_no_ff(&self, root: &Path, rev: &str, message: &str) -> GitResult<MergeOutcome> {
        self.call("merge_no_ff", root, |state| {
            state.merge_no_ff(root, rev, message)
        })
    }

    async fn merge_ff_only(&self, root: &Path, rev: &str) -> GitResult<()> {
        self.call("merge_ff_only", root, |state| {
            state.merge_ff_only(root, rev)
        })
    }

    async fn merge_abort(&self, root: &Path) -> GitResult<()> {
        self.call("merge_abort", root, |state| {
            state.end_merge(root, &["merge", "--abort"])
        })
    }

    async fn reset_merge(&self, root: &Path) -> GitResult<()> {
        self.call("reset_merge", root, |state| state.reset_merge(root))
    }

    async fn reset_hard(&self, root: &Path, rev: Option<&str>) -> GitResult<()> {
        self.call("reset_hard", root, |state| state.reset_hard(root, rev))
    }

    async fn clean(&self, root: &Path, mode: Clean<'_>) -> GitResult<()> {
        self.call("clean", root, |state| state.clean(root, mode))
    }

    async fn switch_detach(&self, root: &Path, rev: Option<&str>) -> GitResult<()> {
        self.call("switch_detach", root, |state| {
            state.switch_detach(root, rev)
        })
    }

    async fn switch_create(&self, root: &Path, branch: &str) -> GitResult<()> {
        self.call("switch_create", root, |state| {
            state.switch_create(root, branch)
        })
    }

    async fn checkout_reset_branch(
        &self,
        root: &Path,
        branch: &str,
        rev: Option<&str>,
    ) -> GitResult<()> {
        self.call("checkout_reset_branch", root, |state| {
            state.checkout_branch(root, branch, rev, "checkout_reset_branch")
        })
    }

    async fn switch_branch(&self, root: &Path, branch: &str) -> GitResult<()> {
        self.call("switch_branch", root, |state| {
            state.switch_branch(root, branch)
        })
    }

    async fn reset_keep(&self, root: &Path, rev: &str) -> GitResult<()> {
        self.call("reset_keep", root, |state| state.reset_keep(root, rev))
    }

    async fn branch_delete(&self, root: &Path, branch: &str, force: bool) -> GitResult<()> {
        self.call("branch_delete", root, |state| {
            state.branch_delete(root, branch, force)
        })
    }

    async fn update_ref(
        &self,
        root: &Path,
        name: &str,
        sha: &str,
        old: Option<&str>,
    ) -> GitResult<()> {
        self.call("update_ref", root, |state| {
            state.update_ref(root, name, sha, old)
        })
    }

    async fn delete_ref(&self, root: &Path, name: &str, old: Option<&str>) -> GitResult<()> {
        self.call("delete_ref", root, |state| {
            state.delete_ref(root, name, old)
        })
    }

    async fn worktree_add(
        &self,
        root: &Path,
        path: &Path,
        new_branch: Option<&str>,
        base: &str,
    ) -> GitResult<()> {
        self.call("worktree_add", root, |state| {
            state.worktree_add(root, path, new_branch, base)
        })
    }

    async fn worktree_remove(&self, root: &Path, path: &Path) -> GitResult<()> {
        self.call("worktree_remove", root, |state| {
            state.worktree_remove(root, path)
        })
    }

    async fn worktree_prune(&self, root: &Path) -> GitResult<()> {
        self.call("worktree_prune", root, |state| state.worktree_prune(root))
    }

    async fn run(&self, root: &Path, args: &[&str]) -> GitResult<Output> {
        self.call("run", root, |state| {
            // A stub wins; `worktree list --porcelain -z` is otherwise answered
            // from the fake's own registry (the deletion preview reads it raw).
            match state.run(args) {
                Err(_) if args.len() == 2 && args[0] == "show" && args[1].contains(':') => {
                    state.show_blob(root, args)
                }
                Err(_) if args == ["worktree", "list", "--porcelain", "-z"] => {
                    Ok(Output {
                        status: ExitStatus::default(),
                        stdout: porcelain_worktrees(&state.worktrees(root)?),
                        stderr: Vec::new(),
                    })
                }
                answered => answered,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded() -> (tempfile::TempDir, PathBuf, Arc<FakeGit>) {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("repo");
        let fake = FakeGit::new();
        fake.seed(&root, "main", "seed", &[("README.md", "seed\n")]);
        (dir, root, fake)
    }

    fn is_unsupported<T: std::fmt::Debug>(result: GitResult<T>, op: &str) {
        match result {
            Err(GitError::Unsupported { op: got, .. }) => assert_eq!(got, op),
            other => panic!("expected Unsupported from {op}, got {other:?}"),
        }
    }

    #[test]
    fn shas_are_forty_hex_and_recognisable() {
        let (_dir, root, fake) = seeded();
        let sha = fake.tip(&root);
        assert_eq!(sha.len(), 40);
        assert!(sha.starts_with("fa") && is_hex(&sha), "{sha}");
    }

    #[test]
    fn rename_labels_follow_git_pprint_rename() {
        assert_eq!(rename_label("a/b.txt", "a/c.txt"), "a/{b.txt => c.txt}");
        assert_eq!(rename_label("old.txt", "new.txt"), "old.txt => new.txt");
        assert_eq!(rename_label("a/x/f", "b/x/f"), "{a => b}/x/f");
        assert_eq!(
            rename_label("src/a/f.rs", "src/b/f.rs"),
            "src/{a => b}/f.rs"
        );
        assert_eq!(rename_label("d/f", "f"), "d/f => f");
        assert_eq!(rename_label("f", "d/f"), "f => d/f");
        assert_eq!(rename_label("a/f", "a/b/f"), "a/{ => b}/f");
    }

    #[tokio::test]
    async fn resolve_grammar() {
        let (_dir, root, fake) = seeded();
        let first = fake.tip(&root);
        let second = fake.commit_files(&root, "second", &[("a.txt", "a\n")]);
        let git: &dyn Git = &*fake;
        let resolve = |rev: &'static str| {
            let root = root.clone();
            async move { git.resolve(&root, rev).await }
        };
        assert_eq!(resolve("HEAD").await.unwrap(), Some(second.clone()));
        assert_eq!(resolve("main").await.unwrap(), Some(second.clone()));
        assert_eq!(
            resolve("refs/heads/main").await.unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            git.resolve(&root, &second).await.unwrap(),
            Some(second.clone())
        );
        assert_eq!(resolve("HEAD^").await.unwrap(), Some(first.clone()));
        assert_eq!(resolve("HEAD^1").await.unwrap(), Some(first.clone()));
        assert_eq!(resolve("HEAD^0").await.unwrap(), Some(second.clone()));
        assert_eq!(
            resolve("HEAD^{commit}").await.unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            resolve("HEAD^^{commit}").await.unwrap(),
            Some(first.clone())
        );
        assert_eq!(resolve("HEAD^2").await.unwrap(), None);
        assert_eq!(resolve("HEAD^^").await.unwrap(), None);
        assert_eq!(resolve("MERGE_HEAD").await.unwrap(), None);
        assert_eq!(resolve("no-such").await.unwrap(), None);
        assert_eq!(resolve("refs/heads/no-such").await.unwrap(), None);
        // Prefixes: the full sha's unique tail-distinct prefix resolves; the
        // shared `fa000…` prefix is ambiguous.
        assert!(matches!(
            resolve("fa00").await,
            Err(GitError::Failed { .. })
        ));
        let unknown = format!("fb{}", "0".repeat(38));
        assert_eq!(git.resolve(&root, &unknown).await.unwrap(), None);
        for rev in [
            "HEAD~1",
            "main@{1}",
            "HEAD:README.md",
            "main..HEAD",
            "a...b",
            "@",
            "HEAD^{tree}",
            "bad name",
        ] {
            is_unsupported(git.resolve(&root, rev).await, "resolve");
        }
    }

    #[tokio::test]
    async fn criss_cross_merge_base_is_unsupported() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        fake.create_branch(&root, "x");
        let x1 = fake.commit_files(&root, "x1", &[("x.txt", "x\n")]);
        fake.checkout_branch(&root, "main");
        fake.create_branch(&root, "y");
        let y1 = fake.commit_files(&root, "y1", &[("y.txt", "y\n")]);
        fake.checkout_branch(&root, "x");
        let MergeOutcome::Merged { head: x2 } = git.merge_no_ff(&root, &y1, "x2").await.unwrap()
        else {
            panic!("clean merge");
        };
        fake.checkout_branch(&root, "y");
        let MergeOutcome::Merged { head: y2 } = git.merge_no_ff(&root, &x1, "y2").await.unwrap()
        else {
            panic!("clean merge");
        };
        is_unsupported(git.merge_base(&root, &x2, &y2).await, "merge_base");
    }

    #[tokio::test]
    async fn commit_during_a_conflict_is_unsupported() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        fake.create_branch(&root, "side");
        fake.commit_files(&root, "side", &[("README.md", "side\n")]);
        fake.checkout_branch(&root, "main");
        fake.commit_files(&root, "main", &[("README.md", "main\n")]);
        let outcome = git.merge_no_ff(&root, "side", "merge").await.unwrap();
        assert_eq!(
            outcome,
            MergeOutcome::Conflict {
                paths: vec!["README.md".to_string()]
            }
        );
        let status = git.status(&root, Untracked::All).await.unwrap();
        assert_eq!(status[0].code, "UU");
        is_unsupported(git.commit(&root, "during conflict").await, "commit");
        is_unsupported(git.stage(&root, &["README.md"]).await, "stage");
    }

    #[tokio::test]
    async fn moving_head_over_dirty_tracked_files_is_unsupported() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        let first = fake.tip(&root);
        fake.create_branch(&root, "side");
        fake.commit_files(&root, "side", &[("b.txt", "b\n")]);
        std::fs::write(root.join("README.md"), "dirty\n").unwrap();
        is_unsupported(git.merge_no_ff(&root, &first, "m").await, "merge_no_ff");
        is_unsupported(
            git.switch_detach(&root, Some(&first)).await,
            "switch_detach",
        );
        is_unsupported(
            git.checkout_reset_branch(&root, "other", Some(&first))
                .await,
            "checkout_reset_branch",
        );
    }

    #[tokio::test]
    async fn ignore_negation_and_nested_gitignore_are_unsupported() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        std::fs::write(root.join(".gitignore"), "*.log\n!keep.log\n").unwrap();
        is_unsupported(git.status(&root, Untracked::All).await, "ignore");
        std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join(".gitignore"), "x\n").unwrap();
        is_unsupported(git.status(&root, Untracked::All).await, "ignore");
        is_unsupported(git.stage(&root, &[]).await, "ignore");
    }

    #[tokio::test]
    async fn idle_reset_merge_with_staged_changes_is_unsupported() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        assert_eq!(git.reset_merge(&root).await, Ok(()));
        std::fs::write(root.join("README.md"), "staged\n").unwrap();
        git.stage(&root, &["README.md"]).await.unwrap();
        is_unsupported(git.reset_merge(&root).await, "reset_merge");
    }

    #[tokio::test]
    async fn update_ref_outside_refs_is_unsupported() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        let tip = fake.tip(&root);
        is_unsupported(
            git.update_ref(&root, "HEAD", &tip, None).await,
            "update_ref",
        );
    }

    #[tokio::test]
    async fn run_answers_only_stubbed_prefixes() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        is_unsupported(git.run(&root, &["log", "--oneline"]).await, "run");
        fake.stub_run(&["log", "--oneline"], "abc first\n");
        let output = git.run(&root, &["log", "--oneline", "a..b"]).await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"abc first\n");
        is_unsupported(git.run(&root, &["diff", "--stat"]).await, "run");
    }

    #[tokio::test]
    async fn run_shows_a_file_at_a_revision() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        let tip = fake.tip(&root);
        let shown = git.run(&root, &["show", &format!("{tip}:README.md")]).await.unwrap();
        assert!(shown.status.success());
        assert_eq!(shown.stdout, b"seed
");
        let missing = git.run(&root, &["show", &format!("{tip}:nope.txt")]).await;
        assert!(matches!(missing, Err(GitError::Failed { code: Some(128), .. })), "{missing:?}");
        let unknown = git.run(&root, &["show", "refs/heads/nope:README.md"]).await;
        assert!(matches!(unknown, Err(GitError::Failed { code: Some(128), .. })), "{unknown:?}");
    }

    #[tokio::test]
    async fn injected_failures_and_recorded_calls() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        let lock = GitError::Failed {
            args: vec!["commit".into()],
            code: Some(128),
            stderr: "fatal: Unable to create 'index.lock': File exists.".into(),
            stdout: String::new(),
        };
        fake.fail_next("head", &root, lock.clone());
        assert_eq!(git.head(&root).await, Err(lock));
        assert_eq!(git.head(&root).await.unwrap(), fake.tip(&root));
        let canonical_root = dunce::canonicalize(&root).unwrap();
        assert_eq!(
            fake.calls_to("head"),
            vec![canonical_root.clone(), canonical_root]
        );
        assert!(
            fake.calls_to("commit").is_empty(),
            "builders are not recorded"
        );
    }

    #[tokio::test]
    async fn builders_commit_and_remove_files() {
        let (_dir, root, fake) = seeded();
        let git: &dyn Git = &*fake;
        let added = fake.commit_files(&root, "add", &[("dir/a.txt", "a\n")]);
        assert_eq!(
            std::fs::read_to_string(root.join("dir").join("a.txt")).unwrap(),
            "a\n"
        );
        let removed = fake.commit_removals(&root, "remove", &["dir/a.txt"]);
        assert!(!root.join("dir").join("a.txt").exists());
        assert_eq!(git.resolve(&root, "HEAD^").await.unwrap(), Some(added));
        assert_eq!(fake.tip(&root), removed);
        assert!(git.status(&root, Untracked::All).await.unwrap().is_empty());
    }

    #[test]
    fn a_stray_root_is_not_a_repository() {
        let dir = tempfile::tempdir().expect("temp dir");
        let fake = FakeGit::new();
        let state = fake.lock();
        assert!(matches!(
            state.locate(dir.path()),
            Err(GitError::Failed { .. })
        ));
    }
}
