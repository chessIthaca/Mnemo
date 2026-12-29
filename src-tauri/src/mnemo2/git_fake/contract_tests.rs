// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Contract tests (design §5): each scenario drives only `Git` trait methods
//! and `std::fs`, runs once on `CliGit` in a fresh temp repository and once on
//! a fresh `FakeGit`, and the two labelled observation lists must be equal.
//! Shas print as labels (`c1`, `c2`, … in the order a scenario first sees
//! them); errors compare by kind only (`Ok` / `Failed`), never by message;
//! `Unsupported` from the fake fails the test.
//!
//! Method → contract test (every typed method appears at least once; a change
//! that teaches the fake something new adds its assertion here):
//!
//! | Method | Contract test(s) |
//! |---|---|
//! | `init` | every test (the runner), `contract_status_untracked_modes` (nested checkout) |
//! | `common_dir` | `contract_status_ignores`, `contract_worktrees` |
//! | `top_level` | `contract_worktrees` |
//! | `head` | `contract_commit_head_subject_resolve`, `contract_merges`, `contract_branches` |
//! | `resolve` | `contract_commit_head_subject_resolve`, `contract_merges`, `contract_branches` |
//! | `current_branch` | `contract_branches` |
//! | `merge_in_progress` | `contract_merges` |
//! | `status` | `contract_status_codes`, `contract_status_untracked_modes`, `contract_status_ignores`, `contract_stage_unstage_commit`, `contract_merges`, `contract_reset_and_clean` |
//! | `diff_numstat` | `contract_numstat_and_names` |
//! | `diff_names` | `contract_numstat_and_names`, `contract_stage_unstage_commit` |
//! | `merge_base` | `contract_ancestry` |
//! | `is_ancestor` | `contract_ancestry`, `contract_switch_and_reset_keep` (fast-forward vs. rewrite) |
//! | `count_commits` | `contract_ancestry`, `contract_merges` |
//! | `subject` | `contract_commit_head_subject_resolve`, `contract_merges` |
//! | `refs` | `contract_refs` |
//! | `worktrees` | `contract_worktrees` |
//! | `stage` | `contract_stage_unstage_commit`, `contract_status_codes` (and setup everywhere) |
//! | `unstage` | `contract_stage_unstage_commit` |
//! | `commit` | `contract_commit_head_subject_resolve`, `contract_stage_unstage_commit` (and setup everywhere) |
//! | `commit_paths` | `contract_commit_paths` |
//! | `merge_no_ff` | `contract_merges`, `contract_ancestry` |
//! | `merge_ff_only` | `contract_merges` |
//! | `merge_abort` | `contract_merges` |
//! | `reset_merge` | `contract_merges` |
//! | `reset_hard` | `contract_reset_and_clean` |
//! | `clean` | `contract_reset_and_clean` |
//! | `switch_detach` | `contract_branches` |
//! | `switch_create` | `contract_branches`, `contract_ancestry`, `contract_merges` |
//! | `checkout_reset_branch` | `contract_branches`, `contract_ancestry`, `contract_merges` |
//! | `switch_branch` | `contract_switch_and_reset_keep` |
//! | `reset_keep` | `contract_switch_and_reset_keep` |
//! | `branch_delete` | `contract_branches` |
//! | `update_ref` | `contract_refs`, `contract_branches` |
//! | `delete_ref` | `contract_refs` |
//! | `worktree_add` | `contract_worktrees`, `contract_branches` |
//! | `worktree_remove` | `contract_worktrees` |
//! | `worktree_prune` | `contract_worktrees` |
//!
//! `run` is a passthrough the fake answers only from stubs; it has no
//! contract (its unit test is in `mod.rs`). `fake_checkout_is_not_a_real_repository`
//! pins the tripwire `.git` file.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use mnemo::project::git_seam::{
    Clean, CliGit, Git, GitError, GitResult, MergeOutcome, StatusEntry, Untracked,
};

use super::FakeGit;

// ---- runners and the sha-label normaliser ----

type Facts = Vec<(String, String)>;
type ScenarioFuture<'a> = Pin<Box<dyn Future<Output = Facts> + 'a>>;
type Scenario = for<'a> fn(&'a dyn Git, &'a Path) -> ScenarioFuture<'a>;

/// Labelled facts of one scenario run, with shas printed as labels.
#[derive(Default)]
struct Observed {
    facts: Facts,
    labels: BTreeMap<String, String>,
}

impl Observed {
    fn fact(&mut self, label: &str, value: impl Into<String>) {
        self.facts.push((label.to_string(), value.into()));
    }

    /// The label of `sha`, assigning the next `cN` on first sight.
    fn sha(&mut self, sha: &str) -> String {
        let next = format!("c{}", self.labels.len() + 1);
        self.labels.entry(sha.to_string()).or_insert(next).clone()
    }

    fn opt_sha(&mut self, sha: Option<String>) -> String {
        match sha {
            Some(sha) => self.sha(&sha),
            None => "None".to_string(),
        }
    }

    /// Record a result by kind; the value on `Ok`.
    fn kind<T>(&mut self, label: &str, result: GitResult<T>) -> Option<T> {
        match result {
            Ok(value) => {
                self.fact(label, "Ok");
                Some(value)
            }
            Err(GitError::Failed { .. }) => {
                self.fact(label, "Failed");
                None
            }
            Err(GitError::Spawn { root, message }) => {
                panic!(
                    "{label}: could not start git in {}: {message}",
                    root.display()
                )
            }
            Err(GitError::Unsupported { op, detail }) => {
                panic!("{label}: fake git does not support {op}: {detail}")
            }
        }
    }

    /// Record the resolved sha (or `None`) of `rev`.
    async fn resolve(&mut self, git: &dyn Git, root: &Path, rev: &str) {
        self.resolve_as(git, root, rev, &format!("resolve {rev}"))
            .await;
    }

    /// `resolve` under a fixed label, for revisions that contain a sha.
    async fn resolve_as(&mut self, git: &dyn Git, root: &Path, rev: &str, label: &str) {
        let resolved = must(label, git.resolve(root, rev).await);
        let value = self.opt_sha(resolved);
        self.fact(label, value);
    }

    async fn head(&mut self, git: &dyn Git, root: &Path, label: &str) -> String {
        let head = must(label, git.head(root).await);
        let value = self.sha(&head);
        self.fact(label, value);
        head
    }

    async fn status(&mut self, git: &dyn Git, root: &Path, label: &str, untracked: Untracked) {
        let entries = must(label, git.status(root, untracked).await);
        self.fact(label, status_text(&entries));
    }

    fn disk(&mut self, label: &str, root: &Path) {
        self.fact(label, disk_text(root));
    }

    fn done(self) -> Facts {
        self.facts
    }
}

/// A setup step's value; any error fails the test.
fn must<T>(label: &str, result: GitResult<T>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{label}: {error}"),
    }
}

fn status_text(entries: &[StatusEntry]) -> String {
    entries
        .iter()
        .map(StatusEntry::line)
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Every file under `root` with its contents, skipping `.git` entries (a
/// real repository directory or a fake tripwire file) and the fake's
/// `.fakegit`.
fn disk_text(root: &Path) -> String {
    fn visit(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        for name in names {
            if name == ".git" || (prefix.is_empty() && name == ".fakegit") {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let path = dir.join(&name);
            if path.is_dir() {
                out.push(format!("{rel}/"));
                visit(&path, &rel, out);
            } else {
                let bytes = std::fs::read(&path).expect("read file");
                out.push(format!(
                    "{rel}={}",
                    String::from_utf8_lossy(&bytes).escape_debug()
                ));
            }
        }
    }
    let mut out = Vec::new();
    visit(root, "", &mut out);
    out.join("; ")
}

/// `path` relative to `base` with `/` separators, both normalised (a path
/// that no longer exists uses its canonical parent).
fn rel(base: &Path, path: &Path) -> String {
    let base = dunce::canonicalize(base).expect("canonical base");
    let path = dunce::canonicalize(path).unwrap_or_else(|_| {
        let parent = dunce::canonicalize(path.parent().expect("parent")).expect("canonical parent");
        parent.join(path.file_name().expect("name"))
    });
    path.strip_prefix(&base)
        .unwrap_or_else(|_| panic!("{} is not under {}", path.display(), base.display()))
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn write(root: &Path, rel: &str, contents: &[u8]) {
    let path = rel
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part));
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create dirs");
    std::fs::write(path, contents).expect("write");
}

fn remove(root: &Path, rel: &str) {
    let path = rel
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part));
    std::fs::remove_file(path).expect("remove");
}

/// Write `files`, stage everything, commit; returns the sha.
async fn commit_all(git: &dyn Git, root: &Path, message: &str, files: &[(&str, &str)]) -> String {
    for (path, contents) in files {
        write(root, path, contents.as_bytes());
    }
    must("stage", git.stage(root, &[]).await);
    must("commit", git.commit(root, message).await)
}

/// Real git: init plus the per-repository config a commit needs. The only
/// raw git in this module.
fn configure_real(root: &Path) {
    for (key, value) in [
        ("user.name", "Contract Test"),
        ("user.email", "contract@example.invalid"),
        ("core.autocrlf", "false"),
        ("commit.gpgsign", "false"),
    ] {
        let status = std::process::Command::new("git")
            .args(["config", key, value])
            .current_dir(root)
            .status()
            .expect("run git config");
        assert!(status.success(), "git config {key}");
    }
}

/// The scenario on real git in a fresh temp repository (`<tmp>/repo`).
async fn run_real(scenario: Scenario) -> Facts {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("repo");
    must("init", CliGit.init(&root, "main").await);
    configure_real(&root);
    scenario(&CliGit, &root).await
}

/// The scenario on a fresh `FakeGit` (`<tmp>/repo`).
async fn run_fake(scenario: Scenario) -> Facts {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("repo");
    let fake = FakeGit::new();
    must("init", fake.init(&root, "main").await);
    scenario(&*fake, &root).await
}

async fn contract(scenario: Scenario) {
    let real = run_real(scenario).await;
    let fake = run_fake(scenario).await;
    for (index, (r, f)) in real.iter().zip(&fake).enumerate() {
        assert_eq!(
            r, f,
            "fact {index} differs (left real git, right fake)\nreal: {real:#?}\nfake: {fake:#?}"
        );
    }
    assert_eq!(
        real.len(),
        fake.len(),
        "fact counts differ\nreal: {real:#?}\nfake: {fake:#?}"
    );
}

// ---- scenarios ----

fn commit_head_subject_resolve<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        write(root, "README.md", b"one\n");
        must("stage", git.stage(root, &[]).await);
        let c1 = must("commit", git.commit(root, "first\n\nbody").await);
        let label = o.sha(&c1);
        o.fact("commit 1", label);
        o.head(git, root, "head 1").await;
        let subject = must("subject", git.subject(root, "HEAD").await);
        o.fact("subject HEAD", subject);
        // A 7-character prefix while it is unique (the fake's shas share
        // their leading digits, so it is checked before the second commit).
        o.resolve_as(git, root, &c1[..7], "resolve 7-char prefix of c1")
            .await;
        let c2 = commit_all(git, root, "second", &[("a.txt", "a\n")]).await;
        let label = o.sha(&c2);
        o.fact("commit 2", label);
        o.head(git, root, "head 2").await;
        for rev in [
            "HEAD",
            "main",
            "refs/heads/main",
            "HEAD^1",
            "HEAD^",
            "HEAD^{commit}",
            "HEAD^2",
            "nope",
            "refs/heads/nope",
        ] {
            o.resolve(git, root, rev).await;
        }
        o.resolve_as(git, root, &c1, "resolve full sha of c1").await;
        o.resolve_as(
            git,
            root,
            &format!("{c2}^1^{{commit}}"),
            "resolve c2^1^{commit}",
        )
        .await;
        let subject = must("subject", git.subject(root, &c1).await);
        o.fact("subject c1", subject);
        let subject = must("subject", git.subject(root, "main").await);
        o.fact("subject main", subject);
        let missing = git.subject(root, "nope").await;
        o.kind("subject nope", missing);
        o.done()
    })
}

#[tokio::test]
async fn contract_commit_head_subject_resolve() {
    contract(commit_head_subject_resolve).await;
}

fn status_codes<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        commit_all(
            git,
            root,
            "seed",
            &[
                ("a.txt", "a\n"),
                ("b.txt", "b\n"),
                ("c.txt", "c\n"),
                ("d.txt", "d\n"),
                ("e.txt", "e\n"),
            ],
        )
        .await;
        o.status(git, root, "clean", Untracked::All).await;
        write(root, "a.txt", b"a changed\n");
        o.status(git, root, "worktree modify", Untracked::All).await;
        write(root, "b.txt", b"b changed\n");
        must("stage b", git.stage(root, &["b.txt"]).await);
        write(root, "f.txt", b"f\n");
        must("stage f", git.stage(root, &["f.txt"]).await);
        remove(root, "c.txt");
        remove(root, "d.txt");
        let staged_delete = git.stage(root, &["d.txt"]).await;
        o.kind("stage deleted d", staged_delete);
        write(root, "aa-untracked.txt", b"u\n");
        write(root, "e.txt", b"e staged\n");
        must("stage e", git.stage(root, &["e.txt"]).await);
        write(root, "e.txt", b"e staged then changed\n");
        o.status(git, root, "all codes", Untracked::All).await;
        o.status(git, root, "all codes normal", Untracked::Normal)
            .await;
        o.done()
    })
}

#[tokio::test]
async fn contract_status_codes() {
    contract(status_codes).await;
}

fn status_untracked_modes<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        commit_all(
            git,
            root,
            "seed",
            &[("README.md", "r\n"), ("tracked/keep.txt", "k\n")],
        )
        .await;
        write(root, "newdir/x.txt", b"x\n");
        write(root, "newdir/sub/y.txt", b"y\n");
        write(root, "tracked/new.txt", b"n\n");
        write(root, "tracked/deeper/z.txt", b"z\n");
        let nested = root.join("nested");
        let init = git.init(&nested, "main").await;
        o.kind("init nested", init);
        write(&nested, "inner.txt", b"i\n");
        o.status(git, root, "normal", Untracked::Normal).await;
        o.status(git, root, "all", Untracked::All).await;
        o.done()
    })
}

#[tokio::test]
async fn contract_status_untracked_modes() {
    contract(status_untracked_modes).await;
}

fn status_ignores<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        commit_all(
            git,
            root,
            "seed",
            &[("README.md", "r\n"), ("tracked.log", "t\n")],
        )
        .await;
        commit_all(
            git,
            root,
            "ignores",
            &[(
                ".gitignore",
                "dir/\n*.log\n/target/\na/b.txt\nprefix*\n**/x\n",
            )],
        )
        .await;
        let common = must("common_dir", git.common_dir(root).await);
        write(&common, "info/exclude", b"# local\nexcluded.txt\n");
        for path in [
            "dir/f.txt",
            "sub/dir/g.txt",
            "run.log",
            "deep/run.log",
            "target/out.bin",
            "sub/target/out.bin",
            "a/b.txt",
            "a/c.txt",
            "prefix-file",
            "x",
            "q/x",
            "excluded.txt",
            "keep.txt",
        ] {
            write(root, path, b"content\n");
        }
        write(root, "tracked.log", b"tracked and changed\n");
        o.status(git, root, "all", Untracked::All).await;
        o.status(git, root, "normal", Untracked::Normal).await;
        o.done()
    })
}

#[tokio::test]
async fn contract_status_ignores() {
    contract(status_ignores).await;
}

fn stage_unstage_commit<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        write(root, "a.txt", b"a\n");
        write(root, "b.txt", b"b\n");
        let staged = git.stage(root, &["a.txt"]).await;
        o.kind("stage a", staged);
        o.status(git, root, "after stage a", Untracked::All).await;
        let c1 = git.commit(root, "only a").await;
        let c1 = o.kind("commit only a", c1).expect("commit");
        let label = o.sha(&c1);
        o.fact("c1", label);
        o.status(git, root, "after commit a", Untracked::All).await;
        write(root, "a.txt", b"a changed\n");
        write(root, "dir/c.txt", b"c\n");
        let staged = git.stage(root, &[]).await;
        o.kind("stage all", staged);
        o.status(git, root, "after add -A", Untracked::All).await;
        let unstaged = git.unstage(root, &["dir/c.txt"]).await;
        o.kind("unstage c", unstaged);
        let unstaged = git.unstage(root, &["a.txt"]).await;
        o.kind("unstage a", unstaged);
        o.status(git, root, "after unstage", Untracked::All).await;
        let staged = git.stage(root, &["a.txt"]).await;
        o.kind("restage a", staged);
        let c2 = git.commit(root, "a and b").await;
        let c2 = o.kind("commit a and b", c2).expect("commit");
        let label = o.sha(&c2);
        o.fact("c2", label);
        o.status(git, root, "after second commit", Untracked::All)
            .await;
        let names = must("diff_names", git.diff_names(root, &c1, &c2).await);
        o.fact("committed paths", names.join(","));
        let empty = git.commit(root, "nothing staged").await;
        o.kind("empty commit", empty);
        remove(root, "b.txt");
        let staged = git.stage(root, &[]).await;
        o.kind("stage deletion with add -A", staged);
        o.status(git, root, "staged deletion", Untracked::All).await;
        let missing = git.stage(root, &["never-existed.txt"]).await;
        o.kind("stage unknown path", missing);
        write(root, "a.txt", b"a again\n");
        let mixed = git.stage(root, &["a.txt", "never-existed.txt"]).await;
        o.kind("stage known with unknown path", mixed);
        o.status(git, root, "after failed mixed stage", Untracked::All)
            .await;
        remove(root, "a.txt");
        let deleted = git.stage(root, &["a.txt"]).await;
        o.kind("stage deleted a", deleted);
        o.status(git, root, "after staging deleted a", Untracked::All)
            .await;
        o.done()
    })
}

#[tokio::test]
async fn contract_stage_unstage_commit() {
    contract(stage_unstage_commit).await;
}

fn commit_paths<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let c1 = commit_all(
            git,
            root,
            "seed",
            &[
                ("a.txt", "alpha original\n"),
                ("b.txt", "bravo original\n"),
                ("c.txt", "charlie original\n"),
                ("d.txt", "delta original\n"),
                ("e.txt", "echo original\n"),
                ("f.txt", "foxtrot original\n"),
                ("g.txt", "golf original\n"),
                ("shared.txt", "shared base\n"),
            ],
        )
        .await;
        o.sha(&c1);

        // 1. A staged-then-edited (MM) file stays as it is while another
        // changed file is committed by path.
        write(root, "a.txt", b"alpha staged\n");
        must("stage a", git.stage(root, &["a.txt"]).await);
        write(root, "a.txt", b"alpha worktree\n");
        write(root, "b.txt", b"bravo worktree\n");
        o.status(git, root, "status before case 1", Untracked::All)
            .await;
        let result = git.commit_paths(root, "commit b only", &["b.txt"]).await;
        let c2 = o.kind("case 1 commit b only", result).expect("commit b");
        o.head(git, root, "case 1 head").await;
        let names = must("case 1 names", git.diff_names(root, &c1, &c2).await);
        o.fact("case 1 committed", names.join(","));
        o.status(git, root, "case 1 status", Untracked::All).await;

        // 2. A deletion that is already staged is committed by path without
        // staging it again, and another staged file stays staged.
        remove(root, "c.txt");
        must("stage c deletion", git.stage(root, &["c.txt"]).await);
        write(root, "d.txt", b"delta staged\n");
        must("stage d", git.stage(root, &["d.txt"]).await);
        o.status(git, root, "status before case 2", Untracked::All)
            .await;
        let result = git
            .commit_paths(root, "commit c deletion", &["c.txt"])
            .await;
        let c3 = o
            .kind("case 2 commit c deletion", result)
            .expect("commit deletion");
        o.head(git, root, "case 2 head").await;
        let names = must("case 2 names", git.diff_names(root, &c2, &c3).await);
        o.fact("case 2 committed", names.join(","));
        o.status(git, root, "case 2 status", Untracked::All).await;

        // 3. A file staged and then edited again: the commit holds the disk
        // version and the status is clean for it afterwards.
        write(root, "e.txt", b"echo staged\n");
        must("stage e", git.stage(root, &["e.txt"]).await);
        write(root, "e.txt", b"echo worktree\n");
        o.status(git, root, "status before case 3", Untracked::All)
            .await;
        let result = git.commit_paths(root, "commit e", &["e.txt"]).await;
        let c4 = o.kind("case 3 commit e", result).expect("commit e");
        o.head(git, root, "case 3 head").await;
        let names = must("case 3 names", git.diff_names(root, &c3, &c4).await);
        o.fact("case 3 committed", names.join(","));
        o.status(git, root, "case 3 status", Untracked::All).await;

        // 4. An untracked path with a changed tracked one: rejected, HEAD,
        // index and status unchanged.
        write(root, "f.txt", b"foxtrot changed\n");
        write(root, "untracked.txt", b"november untracked\n");
        o.status(git, root, "status before case 4", Untracked::All)
            .await;
        let result = git
            .commit_paths(root, "bad paths", &["f.txt", "untracked.txt"])
            .await;
        o.kind("case 4 untracked path", result);
        o.head(git, root, "case 4 head").await;
        let names = must("case 4 names", git.diff_names(root, &c4, "HEAD").await);
        o.fact("case 4 committed", names.join(","));
        o.status(git, root, "case 4 status", Untracked::All).await;

        // 5. A tracked path without any change: nothing to commit.
        let result = git.commit_paths(root, "unchanged", &["g.txt"]).await;
        o.kind("case 5 unchanged path", result);
        o.head(git, root, "case 5 head").await;
        let names = must("case 5 names", git.diff_names(root, &c4, "HEAD").await);
        o.fact("case 5 committed", names.join(","));
        o.status(git, root, "case 5 status", Untracked::All).await;

        // 6. An empty slice while something is staged fails instead of
        // committing the whole index.
        let result = git.commit_paths(root, "empty paths", &[]).await;
        o.kind("case 6 empty slice", result);
        o.head(git, root, "case 6 head").await;
        let names = must("case 6 names", git.diff_names(root, &c4, "HEAD").await);
        o.fact("case 6 committed", names.join(","));
        o.status(git, root, "case 6 status", Untracked::All).await;

        // 7. During a conflicting merge: rejected, then abort.
        remove(root, "untracked.txt");
        let reset = git.reset_hard(root, None).await;
        o.kind("reset before merge", reset);
        o.status(git, root, "status before merge setup", Untracked::All)
            .await;
        must("switch -c theirs", git.switch_create(root, "theirs").await);
        commit_all(git, root, "theirs", &[("shared.txt", "shared theirs\n")]).await;
        must(
            "checkout main",
            git.checkout_reset_branch(root, "main", Some(&c4)).await,
        );
        let c5 = commit_all(git, root, "main", &[("shared.txt", "shared ours\n")]).await;
        o.sha(&c5);
        let conflict = must(
            "merge theirs",
            git.merge_no_ff(root, "theirs", "merge theirs").await,
        );
        o.fact("conflict", format!("{conflict:?}"));
        let in_progress = must("merge_in_progress", git.merge_in_progress(root).await);
        o.fact("merge in progress", in_progress.to_string());
        o.status(git, root, "case 7 status during merge", Untracked::All)
            .await;
        let result = git
            .commit_paths(root, "during merge", &["shared.txt"])
            .await;
        o.kind("case 7 commit during merge", result);
        o.head(git, root, "case 7 head").await;
        let names = must("case 7 names", git.diff_names(root, &c5, "HEAD").await);
        o.fact("case 7 committed", names.join(","));
        let aborted = git.merge_abort(root).await;
        o.kind("case 7 merge --abort", aborted);
        o.status(git, root, "case 7 status after abort", Untracked::All)
            .await;
        o.head(git, root, "case 7 head after abort").await;
        o.done()
    })
}

#[tokio::test]
async fn contract_commit_paths() {
    contract(commit_paths).await;
}

fn numstat_and_names<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        write(root, "bin.dat", b"abc\0def\n");
        let c1 = commit_all(
            git,
            root,
            "before",
            &[
                ("keep.txt", "keep\n"),
                ("del.txt", "delete me\nalpha\n"),
                ("mod.txt", "l1\nl2\nl3\nl4\nl5\nl6\n"),
                (
                    "dir/moved.txt",
                    "a file that moves inside dir\nwith two lines\n",
                ),
                ("top.txt", "a file that moves to another directory\n"),
                ("z.txt", "z\n"),
            ],
        )
        .await;
        remove(root, "del.txt");
        remove(root, "dir/moved.txt");
        remove(root, "top.txt");
        write(root, "bin.dat", b"xyz\0uvw\n");
        let c2 = commit_all(
            git,
            root,
            "after",
            &[
                ("new.txt", "brand\nnew\nfile\n"),
                ("mod.txt", "l1\nnew\nl2\nl3\nl5\nREPLACED\n"),
                (
                    "dir/renamed.txt",
                    "a file that moves inside dir\nwith two lines\n",
                ),
                ("other/top2.txt", "a file that moves to another directory\n"),
                ("z.txt", "z\nzz\n"),
            ],
        )
        .await;
        let numstat = must("diff_numstat", git.diff_numstat(root, &c1, &c2).await);
        o.fact("numstat", numstat);
        let names = must("diff_names", git.diff_names(root, &c1, &c2).await);
        o.fact("names", names.join(","));
        let numstat = must(
            "diff_numstat reverse",
            git.diff_numstat(root, &c2, &c1).await,
        );
        o.fact("numstat reverse", numstat);
        let first_parent = format!("{c2}^1");
        let numstat = must(
            "diff_numstat ^1",
            git.diff_numstat(root, &first_parent, &c2).await,
        );
        o.fact("numstat ^1", numstat);
        let unknown = git.diff_numstat(root, "nope", &c2).await;
        o.kind("numstat unknown", unknown);
        o.done()
    })
}

#[tokio::test]
async fn contract_numstat_and_names() {
    contract(numstat_and_names).await;
}

fn ancestry<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let c1 = commit_all(git, root, "base", &[("base.txt", "b\n")]).await;
        o.sha(&c1);
        must("switch -c", git.switch_create(root, "side").await);
        let s1 = commit_all(git, root, "side", &[("side.txt", "s\n")]).await;
        o.sha(&s1);
        must(
            "checkout main",
            git.checkout_reset_branch(root, "main", Some(&c1)).await,
        );
        let m1 = commit_all(git, root, "main", &[("main.txt", "m\n")]).await;
        o.sha(&m1);
        let base = must("merge_base", git.merge_base(root, "main", "side").await);
        let value = o.opt_sha(base);
        o.fact("merge_base main side", value);
        for (a, b) in [
            (c1.as_str(), "side"),
            ("side", "main"),
            ("main", "side"),
            ("main", "main"),
        ] {
            let answer = must("is_ancestor", git.is_ancestor(root, a, b).await);
            let a = if a == c1 { "c1" } else { a };
            o.fact(&format!("is_ancestor {a} {b}"), answer.to_string());
        }
        for (a, b) in [("main", "side"), ("side", "main"), (c1.as_str(), "main")] {
            let count = must("count_commits", git.count_commits(root, a, b).await);
            let a = if a == c1 { "c1" } else { a };
            o.fact(&format!("count {a}..{b}"), count.to_string());
        }
        let merged = must("merge", git.merge_no_ff(root, "side", "merge side").await);
        let MergeOutcome::Merged { head } = merged else {
            panic!("clean merge expected");
        };
        let label = o.sha(&head);
        o.fact("merge", label);
        let base = must("merge_base", git.merge_base(root, "HEAD", "side").await);
        let value = o.opt_sha(base);
        o.fact("merge_base HEAD side", value);
        let base = must("merge_base", git.merge_base(root, &m1, &s1).await);
        let value = o.opt_sha(base);
        o.fact("merge_base m1 s1", value);
        let answer = must("is_ancestor", git.is_ancestor(root, "side", "HEAD").await);
        o.fact("is_ancestor side HEAD", answer.to_string());
        let count = must("count", git.count_commits(root, &c1, "HEAD").await);
        o.fact("count c1..HEAD", count.to_string());
        let count = must("count", git.count_commits(root, "HEAD", &c1).await);
        o.fact("count HEAD..c1", count.to_string());
        let unknown = git.is_ancestor(root, "nope", "HEAD").await;
        o.kind("is_ancestor unknown", unknown);
        o.done()
    })
}

#[tokio::test]
async fn contract_ancestry() {
    contract(ancestry).await;
}

fn refs<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let c1 = commit_all(git, root, "one", &[("a.txt", "1\n")]).await;
        o.sha(&c1);
        let c2 = commit_all(git, root, "two", &[("a.txt", "2\n")]).await;
        o.sha(&c2);
        for (name, sha) in [
            ("refs/mnemo/remote/b", c1.as_str()),
            ("refs/mnemo/remote/a", c2.as_str()),
            ("refs/mnemo/other", c1.as_str()),
        ] {
            let result = git.update_ref(root, name, sha, None).await;
            o.kind(&format!("update_ref {name}"), result);
        }
        let list = |o: &mut Observed, label: &str, refs: Vec<(String, String)>| {
            let text = refs
                .iter()
                .map(|(name, sha)| format!("{name}={}", o.sha(sha)))
                .collect::<Vec<_>>()
                .join(",");
            o.fact(label, text);
        };
        list(
            &mut o,
            "refs remote",
            must("refs", git.refs(root, "refs/mnemo/remote/").await),
        );
        let mismatch = git
            .update_ref(root, "refs/mnemo/remote/b", &c2, Some(&c2))
            .await;
        o.kind("update_ref wrong old", mismatch);
        let matching = git
            .update_ref(root, "refs/mnemo/remote/b", &c2, Some(&c1))
            .await;
        o.kind("update_ref right old", matching);
        let mismatch = git.delete_ref(root, "refs/mnemo/remote/a", Some(&c1)).await;
        o.kind("delete_ref wrong old", mismatch);
        let deleted = git.delete_ref(root, "refs/mnemo/remote/a", None).await;
        o.kind("delete_ref", deleted);
        let deleted = git.delete_ref(root, "refs/mnemo/other", Some(&c1)).await;
        o.kind("delete_ref right old", deleted);
        list(
            &mut o,
            "refs mnemo",
            must("refs", git.refs(root, "refs/mnemo/").await),
        );
        list(
            &mut o,
            "refs heads",
            must("refs", git.refs(root, "refs/heads/").await),
        );
        o.done()
    })
}

#[tokio::test]
async fn contract_refs() {
    contract(refs).await;
}

fn branches<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let c1 = commit_all(git, root, "base", &[("base.txt", "b\n")]).await;
        o.sha(&c1);
        let branch = must("current_branch", git.current_branch(root).await);
        o.fact("branch at start", format!("{branch:?}"));
        let created = git.switch_create(root, "feature").await;
        o.kind("switch -c feature", created);
        let branch = must("current_branch", git.current_branch(root).await);
        o.fact("branch after switch -c", format!("{branch:?}"));
        let f1 = commit_all(git, root, "feature", &[("feature.txt", "f\n")]).await;
        o.sha(&f1);
        let existing = git.switch_create(root, "main").await;
        o.kind("switch -c existing", existing);
        let detached = git.switch_detach(root, None).await;
        o.kind("switch --detach", detached);
        let branch = must("current_branch", git.current_branch(root).await);
        o.fact("branch when detached", format!("{branch:?}"));
        o.head(git, root, "detached head").await;
        let detached = git.switch_detach(root, Some("main")).await;
        o.kind("switch --detach main", detached);
        o.head(git, root, "detached at main").await;
        o.disk("files at main", root);
        let reset = git.checkout_reset_branch(root, "reset-me", Some(&f1)).await;
        o.kind("checkout -B reset-me f1", reset);
        let branch = must("current_branch", git.current_branch(root).await);
        o.fact("branch after checkout -B", format!("{branch:?}"));
        o.disk("files at f1", root);
        let back = git.checkout_reset_branch(root, "main", Some(&c1)).await;
        o.kind("checkout -B main c1", back);
        o.resolve(git, root, "reset-me").await;
        let merged = git.update_ref(root, "refs/heads/merged-b", &c1, None).await;
        o.kind("create merged-b", merged);
        let deleted = git.branch_delete(root, "merged-b", false).await;
        o.kind("branch -d merged", deleted);
        let unmerged = git.branch_delete(root, "feature", false).await;
        o.kind("branch -d unmerged", unmerged);
        let forced = git.branch_delete(root, "feature", true).await;
        o.kind("branch -D unmerged", forced);
        let missing = git.branch_delete(root, "feature", true).await;
        o.kind("branch -D missing", missing);
        let linked = root.parent().expect("parent").join("wt-b");
        let added = git.worktree_add(root, &linked, Some("wt-b"), "HEAD").await;
        o.kind("worktree add wt-b", added);
        let in_use = git.branch_delete(root, "wt-b", true).await;
        o.kind("branch -D checked out elsewhere", in_use);
        let current = git.branch_delete(root, "main", true).await;
        o.kind("branch -D current", current);
        let refs = must("refs", git.refs(root, "refs/heads/").await);
        let names: Vec<String> = refs.into_iter().map(|(name, _)| name).collect();
        o.fact("branches", names.join(","));
        o.done()
    })
}

#[tokio::test]
async fn contract_branches() {
    contract(branches).await;
}

fn worktrees<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let base = root.parent().expect("parent").to_path_buf();
        let c1 = commit_all(
            git,
            root,
            "base",
            &[("base.txt", "b\n"), ("sub/inner.txt", "i\n")],
        )
        .await;
        o.sha(&c1);
        let wt_a = base.join("wt-a");
        let wt_d = base.join("wt-d");
        let added = git.worktree_add(root, &wt_a, Some("wt/a"), "main").await;
        o.kind("worktree add -b", added);
        let added = git.worktree_add(root, &wt_d, None, "HEAD").await;
        o.kind("worktree add --detach", added);
        let list = |o: &mut Observed,
                    label: &str,
                    entries: Vec<mnemo::project::git_seam::WorktreeEntry>| {
            let mut rows: Vec<String> = entries
                .iter()
                .map(|entry| {
                    let head = o.opt_sha(entry.head.clone());
                    format!(
                        "{} head={head} branch={:?} prunable={}",
                        rel(&base, &entry.path),
                        entry.branch,
                        entry.prunable
                    )
                })
                .collect();
            // Main first, then the linked worktrees as a set.
            let main = if rows.is_empty() {
                String::new()
            } else {
                rows.remove(0)
            };
            rows.sort();
            o.fact(label, format!("{main} || {}", rows.join(" | ")));
        };
        list(
            &mut o,
            "worktrees",
            must("worktrees", git.worktrees(root).await),
        );
        porcelain(&mut o, "worktree list --porcelain -z", git, root, &base).await;
        list(
            &mut o,
            "worktrees from linked",
            must("worktrees", git.worktrees(&wt_a).await),
        );
        let top = must("top_level", git.top_level(&root.join("sub")).await);
        o.fact("top_level main/sub", rel(&base, &top));
        let top = must("top_level", git.top_level(&wt_a.join("sub")).await);
        o.fact("top_level wt-a/sub", rel(&base, &top));
        let main_common = must("common_dir", git.common_dir(root).await);
        let linked_common = must("common_dir", git.common_dir(&wt_a).await);
        o.fact(
            "common_dir shared",
            (dunce::canonicalize(&main_common).ok() == dunce::canonicalize(&linked_common).ok())
                .to_string(),
        );
        o.fact("common_dir absolute", main_common.is_absolute().to_string());
        o.disk("files in wt-a", &wt_a);
        o.head(git, &wt_a, "wt-a head").await;
        let branch = must("current_branch", git.current_branch(&wt_a).await);
        o.fact("wt-a branch", format!("{branch:?}"));
        let occupied = base.join("occupied");
        write(&occupied, "file.txt", b"x\n");
        let refused = git.worktree_add(root, &occupied, None, "HEAD").await;
        o.kind("worktree add onto occupied path", refused);
        let refused = git
            .worktree_add(root, &wt_a, Some("wt/again"), "HEAD")
            .await;
        o.kind("worktree add onto registered path", refused);
        let taken = git
            .worktree_add(root, &base.join("wt-e"), Some("wt/a"), "HEAD")
            .await;
        o.kind("worktree add existing branch", taken);
        let removed = git.worktree_remove(root, &wt_d).await;
        o.kind("worktree remove", removed);
        o.fact("wt-d exists after remove", wt_d.exists().to_string());
        let main_removed = git.worktree_remove(root, root).await;
        o.kind("worktree remove main", main_removed);
        std::fs::remove_dir_all(&wt_a).expect("delete wt-a folder");
        list(
            &mut o,
            "after deleting the wt-a folder",
            must("worktrees", git.worktrees(root).await),
        );
        porcelain(&mut o, "porcelain after deleting wt-a", git, root, &base).await;
        let pruned = git.worktree_prune(root).await;
        o.kind("worktree prune", pruned);
        list(
            &mut o,
            "after prune",
            must("worktrees", git.worktrees(root).await),
        );
        o.done()
    })
}

/// The raw `worktree list --porcelain -z` passthrough (the deletion preview
/// reads it): the listed paths, main first, and each record's branch or
/// `detached` and `prunable` lines, NUL-split.
async fn porcelain(o: &mut Observed, label: &str, git: &dyn Git, root: &Path, base: &Path) {
    let output = must(
        "worktree list",
        git.run(root, &["worktree", "list", "--porcelain", "-z"]).await,
    );
    o.fact(&format!("{label} exit"), output.status.success().to_string());
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut records: Vec<String> = text
        .split("\0\0")
        .filter(|record| !record.is_empty())
        .map(|record| {
            record
                .split('\0')
                .map(|line| match line.split_once(' ') {
                    Some(("worktree", path)) => format!("worktree {}", rel(base, Path::new(path))),
                    Some(("HEAD", _)) => "HEAD".to_string(),
                    Some(("prunable", _)) => "prunable".to_string(),
                    _ => line.to_string(),
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    let main = if records.is_empty() {
        String::new()
    } else {
        records.remove(0)
    };
    records.sort();
    o.fact(label, format!("{main} || {}", records.join(" | ")));
}

#[tokio::test]
async fn contract_worktrees() {
    contract(worktrees).await;
}

fn merges<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let c1 = commit_all(
            git,
            root,
            "base",
            &[("a.txt", "a\n"), ("shared.txt", "s\n")],
        )
        .await;
        o.sha(&c1);
        must("switch -c side", git.switch_create(root, "side").await);
        let s1 = commit_all(git, root, "side", &[("side.txt", "side\n")]).await;
        o.sha(&s1);
        must(
            "checkout main",
            git.checkout_reset_branch(root, "main", Some(&c1)).await,
        );
        let m1 = commit_all(git, root, "main", &[("main.txt", "main\n")]).await;
        o.sha(&m1);

        // Disjoint changes merge clean.
        let merged = git.merge_no_ff(root, "side", "merge side").await;
        let merged = o.kind("merge side", merged).expect("merge");
        let MergeOutcome::Merged { head: m2 } = merged else {
            panic!("clean merge expected, got {merged:?}");
        };
        let label = o.sha(&m2);
        o.fact("merge side head", label);
        o.disk("files after merge", root);
        o.resolve(git, root, "HEAD^2").await;
        o.resolve(git, root, "HEAD^1").await;
        let subject = must("subject", git.subject(root, "HEAD").await);
        o.fact("merge subject", subject);
        o.status(git, root, "status after merge", Untracked::All)
            .await;

        // Fast-forwardable: still a merge commit.
        must(
            "checkout -B ff",
            git.checkout_reset_branch(root, "ff", None).await,
        );
        let f1 = commit_all(git, root, "ff", &[("ff.txt", "ff\n")]).await;
        o.sha(&f1);
        must(
            "checkout main",
            git.checkout_reset_branch(root, "main", Some(&m2)).await,
        );
        let merged = must("merge ff", git.merge_no_ff(root, "ff", "merge ff").await);
        let MergeOutcome::Merged { head: m3 } = merged else {
            panic!("clean merge expected, got {merged:?}");
        };
        let label = o.sha(&m3);
        o.fact("merge ff head", label);
        o.fact("merge ff made a new commit", (m3 != f1).to_string());
        o.resolve(git, root, "HEAD^2").await;
        let count = must("count", git.count_commits(root, &m2, "HEAD").await);
        o.fact("count m2..HEAD", count.to_string());

        // Already merged: head unchanged.
        let merged = must(
            "merge side again",
            git.merge_no_ff(root, "side", "again").await,
        );
        match merged {
            MergeOutcome::Merged { head } => {
                let label = o.sha(&head);
                o.fact("already merged head", label);
            }
            other => o.fact("already merged head", format!("{other:?}")),
        }

        // Conflict, then abort.
        must(
            "checkout -B theirs",
            git.checkout_reset_branch(root, "theirs", None).await,
        );
        commit_all(git, root, "theirs", &[("shared.txt", "theirs\n")]).await;
        must(
            "checkout main",
            git.checkout_reset_branch(root, "main", Some(&m3)).await,
        );
        let ours = commit_all(git, root, "ours", &[("shared.txt", "ours\n")]).await;
        o.sha(&ours);
        let conflict = must(
            "merge theirs",
            git.merge_no_ff(root, "theirs", "merge theirs").await,
        );
        o.fact("conflict", format!("{conflict:?}"));
        let in_progress = must("merge_in_progress", git.merge_in_progress(root).await);
        o.fact("in progress during conflict", in_progress.to_string());
        let aborted = git.merge_abort(root).await;
        o.kind("merge --abort", aborted);
        o.status(git, root, "status after abort", Untracked::All)
            .await;
        o.head(git, root, "head after abort").await;
        let in_progress = must("merge_in_progress", git.merge_in_progress(root).await);
        o.fact("in progress after abort", in_progress.to_string());
        o.disk("files after abort", root);
        let no_merge = git.merge_abort(root).await;
        o.kind("merge --abort without a merge", no_merge);

        // Conflict, then reset --merge.
        let conflict = must(
            "merge theirs",
            git.merge_no_ff(root, "theirs", "merge theirs").await,
        );
        o.fact("conflict again", format!("{conflict:?}"));
        let reset = git.reset_merge(root).await;
        o.kind("reset --merge", reset);
        let in_progress = must("merge_in_progress", git.merge_in_progress(root).await);
        o.fact("in progress after reset --merge", in_progress.to_string());
        o.status(git, root, "status after reset --merge", Untracked::All)
            .await;
        o.disk("files after reset --merge", root);
        let reset = git.reset_merge(root).await;
        o.kind("reset --merge without a merge", reset);
        o.status(git, root, "status after idle reset --merge", Untracked::All)
            .await;

        // --ff-only.
        must(
            "checkout -B ahead",
            git.checkout_reset_branch(root, "ahead", None).await,
        );
        let a1 = commit_all(git, root, "ahead", &[("ahead.txt", "ahead\n")]).await;
        o.sha(&a1);
        must(
            "checkout main",
            git.checkout_reset_branch(root, "main", Some(&ours)).await,
        );
        let ff = git.merge_ff_only(root, "ahead").await;
        o.kind("merge --ff-only ahead", ff);
        o.head(git, root, "head after ff-only").await;
        o.disk("files after ff-only", root);
        let refused = git.merge_ff_only(root, "theirs").await;
        o.kind("merge --ff-only diverged", refused);
        o.done()
    })
}

#[tokio::test]
async fn contract_merges() {
    contract(merges).await;
}

fn reset_and_clean<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let c1 = commit_all(
            git,
            root,
            "base",
            &[
                ("README.md", "one\n"),
                (
                    ".gitignore",
                    "*.log\n/target/\nnode_modules/\n/.coding/codegraph.db*\n",
                ),
            ],
        )
        .await;
        o.sha(&c1);
        let c2 = commit_all(
            git,
            root,
            "two",
            &[("README.md", "two\n"), ("added/file.txt", "added\n")],
        )
        .await;
        o.sha(&c2);
        write(root, "u.txt", b"untracked\n");
        write(root, "ud/x.txt", b"untracked dir\n");
        write(root, "run.log", b"ignored\n");
        let reset = git.reset_hard(root, Some(&c1)).await;
        o.kind("reset --hard c1", reset);
        o.head(git, root, "head after reset").await;
        o.disk("files after reset", root);
        o.status(git, root, "status after reset", Untracked::All)
            .await;
        write(root, "README.md", b"dirty\n");
        let reset = git.reset_hard(root, None).await;
        o.kind("reset --hard", reset);
        o.disk("files after reset HEAD", root);

        let cleaned = git
            .clean(
                root,
                Clean {
                    ignored: false,
                    excludes: &[],
                },
            )
            .await;
        o.kind("clean -ffd", cleaned);
        o.disk("files after plain clean", root);

        for path in [
            "target/debug/out.bin",
            "web/node_modules/pkg/index.js",
            ".coding/codegraph.db",
            ".coding/codegraph.db-wal",
            ".coding/other.txt",
            "more.log",
            "u2.txt",
        ] {
            write(root, path, b"x\n");
        }
        let cleaned = git
            .clean(
                root,
                Clean {
                    ignored: true,
                    excludes: &["/target/", "node_modules/", "/.coding/codegraph.db*"],
                },
            )
            .await;
        o.kind("clean -ffdx with excludes", cleaned);
        o.disk("files after clean -x", root);
        o.status(git, root, "status after clean -x", Untracked::All)
            .await;
        o.done()
    })
}

#[tokio::test]
async fn contract_reset_and_clean() {
    contract(reset_and_clean).await;
}

/// The head guard's seam (plan be229950): `is_ancestor` tells a fast-forward
/// of a branch from a rewrite, `switch_branch` goes back onto an existing
/// branch at its own commit, and `reset_keep` moves the branch and its files.
fn switch_and_reset_keep<'a>(git: &'a dyn Git, root: &'a Path) -> ScenarioFuture<'a> {
    Box::pin(async move {
        let mut o = Observed::default();
        let c1 = commit_all(git, root, "base", &[("base.txt", "b
")]).await;
        o.sha(&c1);
        let c2 = commit_all(git, root, "forward", &[("forward.txt", "f
")]).await;
        o.sha(&c2);
        let forward = must("is_ancestor", git.is_ancestor(root, &c1, &c2).await);
        o.fact("is_ancestor c1 c2 (fast-forward)", forward.to_string());
        let reset = git.reset_keep(root, &c1).await;
        o.kind("reset --keep c1", reset);
        o.head(git, root, "head after reset --keep").await;
        let branch = must("current_branch", git.current_branch(root).await);
        o.fact("branch after reset --keep", format!("{branch:?}"));
        o.disk("files after reset --keep", root);
        let c3 = commit_all(git, root, "rewrite", &[("rewrite.txt", "r
")]).await;
        o.sha(&c3);
        let rewrite = must("is_ancestor", git.is_ancestor(root, &c2, &c3).await);
        o.fact("is_ancestor c2 c3 (rewrite)", rewrite.to_string());
        let forward_again = git.reset_keep(root, &c2).await;
        o.kind("reset --keep c2", forward_again);
        o.head(git, root, "head after reset --keep c2").await;
        o.disk("files at c2", root);
        let created = git.switch_create(root, "other").await;
        o.kind("switch -c other", created);
        let back = git.reset_keep(root, &c1).await;
        o.kind("reset --keep c1 on other", back);
        let switched = git.switch_branch(root, "main").await;
        o.kind("switch main", switched);
        let branch = must("current_branch", git.current_branch(root).await);
        o.fact("branch after switch", format!("{branch:?}"));
        o.head(git, root, "head after switch").await;
        o.disk("files after switch", root);
        let again = git.switch_branch(root, "main").await;
        o.kind("switch main again", again);
        let missing = git.switch_branch(root, "no-such-branch").await;
        o.kind("switch missing", missing);
        let detached = git.switch_detach(root, Some(&c1)).await;
        o.kind("switch --detach c1", detached);
        let detached_reset = git.reset_keep(root, &c2).await;
        o.kind("reset --keep c2 detached", detached_reset);
        o.head(git, root, "detached head after reset --keep").await;
        let branch = must("current_branch", git.current_branch(root).await);
        o.fact("branch when detached", format!("{branch:?}"));
        o.resolve(git, root, "main").await;
        o.done()
    })
}

#[tokio::test]
async fn contract_switch_and_reset_keep() {
    contract(switch_and_reset_keep).await;
}

#[tokio::test]
async fn fake_checkout_is_not_a_real_repository() {
    let dir = tempfile::tempdir().expect("temp dir");
    let outer = dir.path().join("outer");
    must("init outer", CliGit.init(&outer, "main").await);
    configure_real(&outer);
    commit_all(&CliGit, &outer, "outer", &[("outer.txt", "o\n")]).await;

    let fake = FakeGit::new();
    let inner = outer.join("inner");
    fake.seed(&inner, "main", "seed", &[("f.txt", "x\n")]);
    // A fake checkout directly in the temp folder too: that folder lies in
    // the Mnemo checkout's target/, which the tripwire must protect.
    let loose = dir.path().join("loose");
    fake.seed(&loose, "main", "seed", &[("g.txt", "y\n")]);

    let before = must(
        "status outer",
        CliGit.run(&outer, &["status", "--porcelain"]).await,
    );
    assert!(before.status.success());
    for checkout in [&inner, &loose] {
        let stray = must("stray status", CliGit.run(checkout, &["status"]).await);
        let stderr = String::from_utf8_lossy(&stray.stderr);
        assert!(
            !stray.status.success(),
            "real git must not see a repository in {}",
            checkout.display()
        );
        // Git words the refusal differently across versions: "not a git
        // repository" locally, "gitfile does not point to a valid
        // repository" on newer releases. Either means it saw no repository.
        assert!(
            stderr.contains("not a git repository")
                || stderr.contains("does not point to a valid repository"),
            "{stderr}"
        );
        let toplevel = must(
            "stray rev-parse",
            CliGit
                .run(checkout, &["rev-parse", "--show-toplevel"])
                .await,
        );
        assert!(
            !toplevel.status.success(),
            "rev-parse must not walk up from {}",
            checkout.display()
        );
    }
    let after = must(
        "status outer",
        CliGit.run(&outer, &["status", "--porcelain"]).await,
    );
    assert_eq!(
        before.stdout, after.stdout,
        "the enclosing checkout is unchanged"
    );
    // The fake still works where real git refuses.
    assert_eq!(fake.tip(&inner).len(), 40);
}
