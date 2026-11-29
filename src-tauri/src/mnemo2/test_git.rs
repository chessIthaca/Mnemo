//! `TestGit`: one fixture API for both test tiers (plan 347f4f78, design
//! 3.6). `Real` drives the `git` binary exactly as the suites' old
//! `init_git`/`run_git` helpers did; `Fake` builds the same state in an
//! in-memory [`FakeGit`] without starting a process.

use std::path::Path;
use std::sync::Arc;

use mnemo::project::git_seam::{CliGit, Git};

use super::git_fake::FakeGit;

/// `team/tests.rs`' seed: the files its `init_git` committed.
pub(crate) const TEAM_SEED: &[(&str, &str)] =
    &[("README.md", "seed\n"), (".gitignore", ".worktrees/\n.coding/\n")];

/// `runtime/tests.rs`' seed: the files its `init_git` committed.
pub(crate) const RUNTIME_SEED: &[(&str, &str)] = &[
    ("README.md", "seed\n"),
    (
        ".gitignore",
        ".worktrees/\n.coding/memory.db*\n.coding/codegraph.db*\n.coding/logs/\n.coding/plans/stack.json\n.coding/instance.json\n.coding/tmp/\n",
    ),
];

/// Which git a test's repositories live in.
pub(crate) enum TestGit {
    /// The `git` binary (the real-git tier and the smoke set).
    Real,
    /// The in-memory fake.
    Fake(Arc<FakeGit>),
}

impl TestGit {
    pub(crate) fn fake() -> Self {
        TestGit::Fake(FakeGit::new())
    }

    /// The handle for `TeamRuntimeOptions.git` / `LeadRuntimeOptions.git`.
    pub(crate) fn handle(&self) -> Arc<dyn Git> {
        match self {
            TestGit::Real => mnemo::project::git_seam::cli_git(),
            TestGit::Fake(fake) => fake.clone(),
        }
    }

    /// The same git as a borrowed trait object, for calls that take `&dyn Git`.
    pub(crate) fn as_git(&self) -> &dyn Git {
        match self {
            TestGit::Real => &CliGit,
            TestGit::Fake(fake) => fake.as_ref(),
        }
    }

    /// A repository at `root` on `branch` with `files` committed as `seed`.
    pub(crate) fn init(&self, root: &Path, branch: &str, files: &[(&str, &str)]) {
        match self {
            TestGit::Real => {
                run_real(root, &["init", "-b", branch]);
                run_real(root, &["config", "user.name", "Mnemo2 Test"]);
                run_real(root, &["config", "user.email", "mnemo2@example.invalid"]);
                let mut add = vec!["add", "--"];
                for (path, contents) in files {
                    write_file(root, path, contents);
                    add.push(path);
                }
                run_real(root, &add);
                run_real(root, &["commit", "-m", "seed"]);
            }
            TestGit::Fake(fake) => {
                fake.seed(root, branch, "seed", files);
            }
        }
    }

    /// Write `files` into `checkout`, stage exactly them and commit; returns
    /// the new tip.
    pub(crate) fn commit_files(
        &self,
        checkout: &Path,
        message: &str,
        files: &[(&str, &str)],
    ) -> String {
        match self {
            TestGit::Real => {
                let mut add = vec!["add", "--"];
                for (path, contents) in files {
                    write_file(checkout, path, contents);
                    add.push(path);
                }
                run_real(checkout, &add);
                run_real(checkout, &["commit", "-m", message]);
                self.tip(checkout)
            }
            TestGit::Fake(fake) => fake.commit_files(checkout, message, files),
        }
    }

    /// `add -A` and commit everything in `checkout`; returns the new tip.
    pub(crate) fn commit_all(&self, checkout: &Path, message: &str) -> String {
        match self {
            TestGit::Real => {
                run_real(checkout, &["add", "-A"]);
                run_real(checkout, &["commit", "-m", message]);
                self.tip(checkout)
            }
            TestGit::Fake(fake) => {
                // The fake's futures never wait, so blocking on them is instant.
                futures::executor::block_on(fake.stage(checkout, &[])).expect("fake stage");
                futures::executor::block_on(fake.commit(checkout, message)).expect("fake commit")
            }
        }
    }

    /// `add -- <paths>` without committing.
    pub(crate) fn stage(&self, root: &Path, paths: &[&str]) {
        match self {
            TestGit::Real => {
                let mut add = vec!["add", "--"];
                add.extend_from_slice(paths);
                run_real(root, &add);
            }
            TestGit::Fake(fake) => {
                futures::executor::block_on(fake.stage(root, paths)).expect("fake stage")
            }
        }
    }

    /// `reset -- <paths>`: unstage them.
    pub(crate) fn unstage(&self, root: &Path, paths: &[&str]) {
        match self {
            TestGit::Real => {
                let mut reset = vec!["reset", "-q", "--"];
                reset.extend_from_slice(paths);
                run_real(root, &reset);
            }
            TestGit::Fake(fake) => {
                futures::executor::block_on(fake.unstage(root, paths)).expect("fake unstage")
            }
        }
    }

    /// Stage and commit the files already written at `paths`; returns the
    /// new tip.
    pub(crate) fn commit_paths(&self, checkout: &Path, message: &str, paths: &[&str]) -> String {
        let files: Vec<(String, String)> = paths
            .iter()
            .map(|path| {
                let text = std::fs::read_to_string(checkout.join(path)).expect("read file");
                ((*path).to_string(), text)
            })
            .collect();
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        self.commit_files(checkout, message, &files)
    }

    /// `checkout -b <branch>` at HEAD.
    pub(crate) fn create_branch(&self, root: &Path, branch: &str) {
        match self {
            TestGit::Real => run_real(root, &["checkout", "-b", branch]),
            TestGit::Fake(fake) => fake.create_branch(root, branch),
        }
    }

    /// `checkout <existing branch>`.
    pub(crate) fn checkout_branch(&self, root: &Path, branch: &str) {
        match self {
            TestGit::Real => run_real(root, &["checkout", branch]),
            TestGit::Fake(fake) => fake.checkout_branch(root, branch),
        }
    }

    /// The sha `rev` names; panics when it names nothing.
    pub(crate) fn resolve(&self, root: &Path, rev: &str) -> String {
        futures::executor::block_on(self.as_git().resolve(root, rev))
            .expect("resolve")
            .unwrap_or_else(|| panic!("{rev} names no commit"))
    }

    /// `branch <name> [<start>]`: a new branch, HEAD unchanged.
    pub(crate) fn branch(&self, root: &Path, name: &str, start: Option<&str>) {
        let sha = self.resolve(root, start.unwrap_or("HEAD"));
        futures::executor::block_on(self.as_git().update_ref(
            root,
            &format!("refs/heads/{name}"),
            &sha,
            None,
        ))
        .expect("create the branch");
    }

    /// `worktree add -b <branch> <path> <base>`.
    pub(crate) fn worktree_add(&self, root: &Path, path: &Path, branch: &str, base: &str) {
        futures::executor::block_on(self.as_git().worktree_add(root, path, Some(branch), base))
            .expect("worktree add");
    }

    /// HEAD's sha.
    pub(crate) fn tip(&self, root: &Path) -> String {
        match self {
            TestGit::Real => {
                let output = std::process::Command::new("git")
                    .args(["rev-parse", "HEAD"])
                    .current_dir(root)
                    .output()
                    .expect("git runs");
                assert!(output.status.success(), "git rev-parse HEAD failed");
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            }
            TestGit::Fake(fake) => fake.tip(root),
        }
    }

    /// `status --porcelain -uall` text.
    pub(crate) fn status_text(&self, root: &Path) -> String {
        match self {
            TestGit::Real => {
                let output = std::process::Command::new("git")
                    .args(["status", "--porcelain", "-uall"])
                    .current_dir(root)
                    .output()
                    .expect("git runs");
                String::from_utf8_lossy(&output.stdout).to_string()
            }
            TestGit::Fake(fake) => fake.status_text(root),
        }
    }

    /// Write `text` as the repository's `info/exclude` (`.git/info/exclude`
    /// on real git, the fake's common dir otherwise).
    pub(crate) fn write_exclude(&self, root: &Path, text: &str) {
        let common = match self {
            TestGit::Real => root.join(".git"),
            TestGit::Fake(fake) => futures::executor::block_on(fake.common_dir(root))
                .expect("the fake's common dir"),
        };
        write_file(&common, "info/exclude", text);
    }

    /// The fake; panics on `Real`.
    pub(crate) fn as_fake(&self) -> &FakeGit {
        match self {
            TestGit::Real => panic!("this test runs on real git"),
            TestGit::Fake(fake) => fake,
        }
    }
}

fn write_file(root: &Path, path: &str, contents: &str) {
    let file = root.join(path);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).expect("create the file's folder");
    }
    std::fs::write(&file, contents).expect("write the file");
}

fn run_real(root: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
