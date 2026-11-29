# Git seam: logic tests on a fake git, a small real-git tier

Plan `347f4f78`, step 1 — design only, no product code changes.

- **Date:** 2026-11-28. **Base:** `bc378728` (`team: merge poolCache01`).
- **Why:** plan `f8088ffd` step 9 (`.coding/openspec/changes/check-time/research.md`,
  read from `D:\Mnemo\.worktrees\pool-6`) found that `cargo test --workspace`
  (median 1207 s) is 78–90 % of every check run, and that one test binary, the
  `mnemo_app` lib (the whole `mnemo2` tree), takes ≈1135 s of it at ≈10 % of one
  core: it waits on dozens of concurrent `git.exe` children (`init`, `config`,
  `add`, `commit`, `merge --no-ff`, `worktree add/remove/prune`, `rev-parse`,
  `merge-base`, `status`, `diff --numstat`, `branch -d`), a fresh temp repo per
  test, 32 tests at once. The last two full check runs failed on git timing
  under load (`index.lock`, a 120 s notice wait), not on their branch.
- **User decision (2026-11-28):** automatic tests that do not test git do not
  spawn git. Git goes behind a seam; logic tests use a fake; a small real-git
  tier keeps git behaviour honest. Production always uses real git; there is no
  setting.

## 0. Summary

| | |
|---|---|
| Seam | `mnemo::project::git_seam::Git` — an `async_trait`, `Send + Sync`, 34 typed methods plus one `run` passthrough; error type `GitError` (`Spawn` / `Failed` / `Unsupported`) whose `Display` is today's `phase3::git_error` text. |
| Real | `CliGit` (unit struct) runs exactly today's argument vectors through `tokio::process` with `CREATE_NO_WINDOW`. `cli_git() -> Arc<dyn Git>`. |
| Injection | `git: Arc<dyn Git>` field on `TeamRuntimeOptions` and `LeadRuntimeOptions`; stored on `TeamRuntime` and `RemoteWorkers`; a `git: &dyn Git` parameter on the `worktrees` and `phase3` free functions; a field on `RepoHost`. Never a global. |
| Fake | `FakeGit` (`#[cfg(test)]`, `src-tauri/src/mnemo2/git_fake/`): commits, trees, refs and worktrees in memory, working trees on the real filesystem; a tripwire `.git` file keeps a stray real `git` from walking up into the Mnemo checkout. |
| Contract | 13 contract tests run one scenario against `CliGit` and `FakeGit` and assert equal, label-normalised observations, for every faked operation. |
| Tiers | `team/tests.rs` (477): ≈346 fake candidates, ≈131 real-git tier. `runtime/tests.rs` (104): ≈91 fake, ≈13 real. Real-git tier moves to a gated check command (`--ignored`, `[paths]`); contract tests, `worktrees.rs` tests and a 6-test smoke set stay in the default run. |
| Saving | ≈15 000 estimated git spawns in the two suites; ≈10 700 go away with the fake, ≈4 200 leave the default run with the gate. At the observed ≈65 ms of binary wall time per spawn that is ≈700 s + ≈270 s of the ≈1135 s binary: `cargo test --workspace` from ≈20 min to ≈5 min for a change outside the git modules. |

Spawn counts are static estimates (fixture call graph × spawns per helper,
section 4); each conversion step times its suite before and after.

---

## 1. Inventory

Every git invocation Mnemo's own code makes, by kind. Line numbers are at
`bc378728`. "Via" names the helper: `p3::git` = `phase3::git` (raw `Output`),
`p3::val` = `phase3::git_value` (trimmed stdout or `git_error`), `raw` =
`git_ops::git_raw` (blocking, untrimmed), `r::val` = `team/remote.rs`'s own
`git_value` (`git -C <root>`), `host` = `RepoHost::git` (node side, `git_raw` on
the blocking pool), `guard` = `proof.rs` `RestoreGuard::run_git` (child kept
killable). Paths without a prefix are under `src-tauri/src/mnemo2/`.

### 1.1 Read

**tip — `rev-parse HEAD`**

| Site | Via |
|---|---|
| `phase3.rs:515` (`phase3::tip`) | `p3::val` |
| callers of `phase3::tip`: `team/spawn.rs:296`; `team/audit.rs:512`, `:669`; `team/check_run.rs:1288`, `:1396`, `:1559`, `:1635`; `team/control.rs:1715`; `team/dispatch.rs:1177`, `:1192`; `team/merge.rs:392`, `:498`, `:804`; `team/proving.rs:840`, `:1008`, `:1199`, `:1220`; `team/pump.rs:1920`; `team/remote.rs:1086`, `:1128`, `:1243`; `team/review.rs:106`, `:156`, `:522`, `:578`; `workbench.rs:586` | — |
| `team/proof.rs:601`, `:1476`, `:1720`, `:1792` | `p3::val` |
| `team/proof.rs:835` | `guard` |
| `team/proving.rs:521`, `:1462`, `:1641` | `p3::val` |
| `team/remote.rs:1248`, `:1396` | `r::val` |
| `src/app/worktrees.rs:1116` | `raw` |
| `src/remote/repo.rs:1005` (`head()`) | `host` |

**resolve — `rev-parse [--verify] [--quiet] <rev>`**

| Site | Command | Via |
|---|---|---|
| `src/app/worktrees.rs:124`, `:269`, `:274`, `:618`, `:1298`, `:1305` | `rev-parse --verify <rev>^{commit}` | `raw` |
| `team/deletion.rs:63` (`branch_exists`) | `rev-parse --verify --quiet refs/heads/<b>^{commit}` | `p3::val` |
| `team/deletion.rs:735` | `rev-parse --verify refs/heads/<b>^{commit}` | `p3::val` |
| `team/integrate.rs:74` | `rev-parse --verify --quiet <ref>` | `p3::val` |
| `team/control.rs:1716` | `rev-parse <lead_tip>^2` | `p3::val` |
| `team/dispatch.rs:1180` | `rev-parse <lead>` | `p3::val` |
| `team/merge.rs:396` | `rev-parse refs/heads/<branch>` | `p3::val` |
| `team/review.rs:110`, `:147` | `rev-parse <revision>` | `p3::val` |
| `workbench.rs:570`, `:571`, `:588` | `rev-parse <commit>^1` / `^2` / `<rev>` | `p3::val` |
| `git_view.rs:216`, `:305`, `:308`, `:366` | `rev-parse [--short] --verify --quiet …` | `p3::val` |
| `src/remote/repo.rs:921` | `--git-dir <bare> rev-parse <ref>` | `host` |

**merge in progress — `rev-parse -q --verify MERGE_HEAD`**: `team/control.rs:1714`,
`team/merge.rs:441` (`p3::git`, exit code is the answer).

**current branch**

| Site | Command | Via |
|---|---|---|
| `src/app/worktrees.rs:71` (`current_branch`), `:562`, `:1190`, `:1239` | `rev-parse --abbrev-ref HEAD` | `raw` |
| `team/control.rs:1690`, `team/deletion.rs:219` | `rev-parse --abbrev-ref HEAD` | `p3::val` |
| `team/remote.rs:1149` | `rev-parse --abbrev-ref HEAD` | `r::val` |
| `src/remote/repo.rs:1014` (`branch()`) | `rev-parse --abbrev-ref HEAD` | `host` |
| `project.rs:623` | `symbolic-ref --short HEAD` | `p3::val` |
| `git_view.rs:210` | `symbolic-ref --quiet --short HEAD` | `p3::git` |

`worktrees::current_branch` is called from `team/spawn.rs:268`,
`team/check_run.rs`, `team/control.rs`, `team/dispatch.rs`, `workbench.rs`.

**status**

| Site | Command | Via |
|---|---|---|
| `phase3.rs:544` (`require_clean`) | `status --porcelain` | `p3::val` |
| `phase3.rs:592` (`status_entries`, used by `require_clean_lead:579`, `uncommitted_files:618`, `uncommitted_lead_files:633`) | `status --porcelain -z -uall` | `p3::git` |
| callers: `require_clean` — `team/check_run.rs:1722`, `team/merge.rs:125`, `:391`, `team/review.rs:526`; `require_clean_lead` — `team/control.rs:1729`, `:1735`, `:1765`, `:1772`, `team/merge.rs:363`, `:480`, `:760`; `uncommitted_files` — `team/pump.rs:310`; `uncommitted_lead_files` — `team/dispatch.rs:1403` | | |
| `team/agent_watch.rs:1442`, `team/control.rs:1697`, `team/deletion.rs:749`, `team/merge.rs:202`, `team/proof.rs:607`, `:1482`, `:1726`, `:1793`, `team/proving.rs:1130`, `:1465` | `status --porcelain -uall` | `p3::val` |
| `team/proof.rs:847` | `status --porcelain -uall` | `guard` |
| `team/audit.rs:654` | `status --porcelain` | `p3::val` |
| `team/deletion.rs:205` | `status --porcelain --untracked-files=normal` | `p3::val` |
| `team/remote.rs:1141` | `status --porcelain` | `r::val` |
| `src/app/worktrees.rs:264`, `:566`, `:1198`, `:1293` | `status --porcelain -uall` | `raw` |
| `src/app/worktrees.rs:1064`, `:1102` | `status --porcelain` | `raw` |
| `git_view.rs:188` | `-C <worktree> status --porcelain` | `p3::git` |
| `src/remote/repo.rs:1034` (`dirty()`) | `--no-optional-locks status --porcelain` | `host` |

**diff**

| Site | Command | Via |
|---|---|---|
| `phase3.rs:324` (`changed_paths`; used by `docs_only_change:332`, `review_lane:352`, `team/check_run.rs:378`; `review_lane` by `team/review.rs:171`, via `self.review_lane` at `team/merge.rs:412`, `team/review.rs:254`) | `diff --numstat <base> <tip>` | `p3::val` |
| `phase3.rs:522` (`merge_diff_stats`, used by `team/merge.rs:176`) | `diff --numstat <c>^1 <c>` | `p3::val` |
| `team/proving.rs:1239` | `diff --name-only <base> <tip>` | `p3::git` |
| `quality.rs:495` | `diff --name-only <c>^1 <c> --` | `p3::val` |
| `team/audit.rs:117` | `diff --stat <merge_base> <tip>` | `p3::val` |
| `team/audit.rs:121` | `diff <merge_base> <tip>` | `p3::val` |
| `team/proof.rs:1528`, `:1746`; `team/proving.rs:1610` (`diff_text`) | `diff --no-color --no-ext-diff -U0 <base> <tip>` | `p3::git` |
| `workbench.rs:432` | `diff --no-color --no-ext-diff --no-textconv --unified=3 <base> [<tip>] --` | `p3::val` |
| `team/check_run.rs:1053` | `diff-tree -r --name-only -z <tree_before> <tree_after>` (trees from the agent's `run_checks` tool) | `p3::val` |
| `src/app/worktrees.rs:1121` | `diff --name-only --diff-filter=U` | `raw` |
| `files_view.rs:185`, `:329`; `workbench.rs:608`, `:881` | `ls-files …` | `p3::git` / `Command` |

**merge-base and ancestry**

| Site | Command | Via |
|---|---|---|
| `team/audit.rs:111`, `team/check_run.rs:377`, `team/proving.rs:842`, `:1010`, `:1235`, `:1269`, `team/review.rs:168`, `workbench.rs:598` | `merge-base HEAD <tip>` | `p3::val` |
| `team/proof.rs:1527`, `:1744` | `merge-base <base> <tip>` | `p3::val` |
| `team/merge.rs:776`, `:784`; `git_view.rs:327` | `merge-base --is-ancestor <a> <b>` | `p3::git` |

**commit counts**

| Site | Command | Via |
|---|---|---|
| `src/app/worktrees.rs:1067`, `:1071`, `:1105`, `:1149` | `rev-list --count <a>..<b>` | `raw` |
| `team/deletion.rs:1160` | `rev-list --count HEAD..refs/heads/<b>` | `p3::val` |
| `git_view.rs:235` | `rev-list --count --left-right main...<b>` | `p3::val` |
| `git_view.rs:337` | `rev-list --count main..<b>` | `p3::val` |

**log**

| Site | Command | Via |
|---|---|---|
| `team/dispatch.rs:1138`, `:1194` | `log -1 --format=%s <rev>` | `p3::val` |
| `team/audit.rs:114` | `log --oneline <base>..<tip>` | `p3::val` |
| `git_view.rs:260` | `log --max-count=N --pretty=format:…` | `p3::val` |

**refs and branch lists**

| Site | Command | Via |
|---|---|---|
| `team/deletion.rs:129` | `for-each-ref --format=%(refname) %(ahead-behind:HEAD) refs/heads/` | `p3::val` |
| `team.rs:1618` | `for-each-ref --format=%(refname) refs/mnemo/remote/` | `p3::val` |
| `git_view.rs:220` | `for-each-ref --format=%(refname:short) refs/heads/` | `p3::val` |
| `src/remote/repo.rs:407` | `--git-dir <bare> for-each-ref --sort=-committerdate --format=%(objectname) refs/heads/` | `host` |
| `src/remote/repo.rs:399`, `:950` | `cat-file -e <sha>` | `host` |
| `src/remote/repo.rs:1046`, `:1063` | `check-ref-format [--branch] <name>` | `host` |

**worktree list**: `src/app/worktrees.rs:408` (`raw`), `team/deletion.rs:176`
(`p3::git`), `git_view.rs:178` (`p3::git`) — all `worktree list --porcelain [-z]`.

**repository metadata**

| Site | Command | Via |
|---|---|---|
| `src/app/worktrees.rs:166` (`ensure_screenshot_exclude`) | `rev-parse --git-common-dir` | `raw` |
| `src/app/worktrees.rs:1022` | `rev-parse --show-toplevel` | `raw` |
| `src/project/git_ops.rs:69`, `:86`, `:87` (`content_tree`, used only by the agent's `run_checks` tool) | `rev-parse --git-path index`; `add -A` + `write-tree` on a temp index | `raw` / own |
| `runtime.rs:2081` (`ignore_project_caches`) | `-C <root> rev-parse --git-path info/exclude` | `Command` |
| `git_view.rs:206` | `rev-parse --git-dir` | `p3::git` |
| `src/remote/node.rs:1092` | `--version` | `raw` |

### 1.2 Write

**init**: `project.rs:599` `init --initial-branch=wt/project <root>` (`p3::git`);
`src/remote/repo.rs:730` `init --bare`, `:731`–`:736` `config core.autocrlf
false / gc.auto 0 / core.longpaths true` (`host`).

**stage / commit**: `team/review.rs:552` `add -- <path>`, `:560`, `:568`, `:574`
`reset -- <path>`, `:565` `commit -m <msg>` (all `p3::git`).

**merge**

| Site | Command | Via |
|---|---|---|
| `team/merge.rs:317` (`merge_tip`) | `merge --no-ff <tip> -m <msg>` | `p3::git` |
| `team/merge.rs:455`, `team/control.rs:1761` | `merge --abort` | `p3::git` |
| `team/control.rs:1731` | `reset --merge` | `p3::git` |
| `team/merge.rs:792`, `:798` | `revert --no-edit -m 1 <c>` / `revert --abort` | `p3::git` |
| `src/app/worktrees.rs:1078` | `merge --ff-only <lead>` | `raw` |
| `src/app/worktrees.rs:1112`, `:1128` | `merge --no-ff --no-edit -m <msg> <branch>` / `merge --abort` | `raw` |

**worktree add / remove / prune**

| Site | Command | Via |
|---|---|---|
| `src/app/worktrees.rs:129` | `worktree add -b <branch> <path> <base>` | `raw` |
| `src/app/worktrees.rs:298`, `:625`, `:858`; `team/deletion.rs:1263` | `worktree prune` | `raw` / `p3::git` |
| `src/app/worktrees.rs:299` | `worktree remove --force <path>` | `raw` |
| `src/remote/repo.rs:796` | `--git-dir <bare> worktree add --detach <path> <base>` | `host` |
| `src/remote/repo.rs:877`–`:883` | `--git-dir <bare> worktree prune` | `raw` |

**branch create / switch / delete**

| Site | Command | Via |
|---|---|---|
| `src/app/worktrees.rs:929`, `:1208`, `:1304` | `switch --detach [<base>]` | `raw` |
| `src/app/worktrees.rs:943` | `switch -c <branch>` | `raw` |
| `team/remote.rs:1151`; `src/remote/repo.rs:807` | `checkout -B <branch> [<base>]` | `r::val` / `host` |
| `src/remote/repo.rs:586` | `checkout --detach` | `host` |
| `team/merge.rs:150` | `branch -d <b>` | `p3::val` |
| `team/deletion.rs:1201`; `src/remote/repo.rs:593` | `branch -D <b>` | `p3::val` / `host` |
| `src/app/worktrees.rs:278`, `:1309` | `update-ref -d refs/heads/<b> <old>` | `raw` |

**reset / clean / apply**

| Site | Command | Via |
|---|---|---|
| `src/app/worktrees.rs:930` | `clean -ffdx -e /target/ -e node_modules/ -e /.coding/codegraph.db*` | `raw` |
| `src/app/worktrees.rs:1249`, `:1250` | `reset --hard`, `clean -ffd` | `raw` |
| `team/proof.rs:593`, `:597` (`restore_checkout`) | `reset --hard <tip>`, `clean -ffd` | `p3::git` |
| `team/proof.rs:621` (`restore_now`, sync, drop path) | same | `Command` |
| `team/proof.rs:829` (`RestoreGuard::restore`), `:1568` | same; `apply -R --unidiff-zero --whitespace=nowarn <patch>` | `guard` |
| `team/remote.rs:1153` | `reset --hard <tip>` | `r::val` |
| `src/remote/repo.rs:587`, `:588`, `:803`, `:806` | `reset --hard`, `clean -fd` | `host` |

**other refs**: `team/remote.rs:842` `update-ref -d <ref>`, `:856` `update-ref
<ref> <sha>`; `team.rs:1644` `update-ref -d <ref>`; `git_view.rs:351` `update-ref
-m <msg> refs/heads/main <new> <old>`.

### 1.3 Remote

| Site | Command | Via |
|---|---|---|
| `team/remote.rs:858`–`:863` (hub push) | `bundle create <file> <ref> ^<have>…` | `r::val` |
| `team/remote.rs:1222` | `bundle verify <file>` | `r::val` |
| `team/remote.rs:1225` | `fetch --no-tags <file> +refs/heads/<b>:refs/mnemo/remote/<id>` | `r::val` |
| `src/remote/repo.rs:975`–`:982` (node branch bundle) | `bundle create <file> refs/heads/<b> ^<have>…` | `host` |
| `src/remote/repo.rs:913`, `:920` | `bundle verify`, `fetch <file> <refspec>` | `host` |
| `specs_settings.rs:781` | `clone -c core.symlinks=false --depth 1 -- <url> <target>` | `Command` |

Mnemo never pushes to a git remote.

### 1.4 Out of the seam (stay on the CLI)

- The agent's own git tools: `src/tool/agent/git.rs`, `git_diff.rs`,
  `git_read.rs`, `git_read_tool.rs`, and `run_checks.rs` (its `content_tree`).
  They *are* git for the model.
- `src/project/git_ops.rs` workflow engine (Mnemo1 Run-All); it already has its
  own `GitRunner` / `MockGit` seam.
- `src-tauri/mnemo2-app/src/mnemo2_mcp/hooks.rs:386`–`:497` (the Claude Code
  WorktreeCreate hook, a separate process).
- `src/memory/health.rs:212`, `src/memory/finish_capture.rs`, `src/remote/node.rs:1092`.
- The window views and one-off helpers: `git_view.rs`, `workbench.rs`,
  `files_view.rs`, `quality.rs`, `project.rs`, `specs_settings.rs:781`,
  `runtime.rs:2081`. They keep `phase3::git` / `git_value`; where they call a
  `phase3` helper whose signature gains `git: &dyn Git` they pass `&CliGit`.
  Their tests are small real-git tests and stay in the default run.
- `team/proof.rs` `RestoreGuard::run_git` and `restore_now`: they must keep the
  child handle (kill and reap on drop) and run synchronously from `Drop`. Proof
  tests are real-git tier.

---

## 2. The `Git` trait

### 2.1 Location and shape

New file `src/project/git_seam.rs` in the `mnemo` crate, `pub mod git_seam;` in
`src/project/mod.rs`. The trait is in `mnemo` because `src/app/worktrees.rs` and
`src/remote/repo.rs` live there; `mnemo2` reaches it as
`mnemo::project::git_seam`.

```rust
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type GitResult<T> = Result<T, GitError>;

/// Why a git operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// git could not be started (no binary, bad working directory).
    Spawn { root: PathBuf, message: String },
    /// git ran and exited unsuccessfully.
    Failed { args: Vec<String>, code: Option<i32>, stderr: String, stdout: String },
    /// The fake does not model this operation or input (tests only; the real
    /// implementation never returns it).
    Unsupported { op: &'static str, detail: String },
}

impl std::fmt::Display for GitError {
    // Spawn       => "could not run git in {root}: {message}"          (phase3::git's text)
    // Failed      => "git {args.join(" ")} failed: {stderr.trim()}"
    //                + "\n{stdout.trim()}" when stdout is not empty     (phase3::git_error's text)
    // Unsupported => "fake git does not support {op}: {detail}"
}
impl std::error::Error for GitError {}
impl From<GitError> for String {
    fn from(error: GitError) -> String { error.to_string() }
}

/// Which untracked files `status` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Untracked {
    /// `--untracked-files=normal` (git's default): an untracked directory is one entry `dir/`.
    Normal,
    /// `-uall`: every untracked file.
    All,
}

/// One `git status --porcelain -z` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    /// The two status letters, e.g. `" M"`, `"A "`, `"??"`, `"UU"`.
    pub code: String,
    /// The path (the new path of a rename or copy).
    pub path: String,
    /// The source path of a rename or copy.
    pub orig_path: Option<String>,
}
impl StatusEntry {
    /// The porcelain v1 line `"XY path"` (`"XY orig -> path"` for a rename),
    /// for messages that quote status output.
    pub fn line(&self) -> String;
}

/// What `clean` removes.
#[derive(Debug, Clone, Copy)]
pub struct Clean<'a> {
    /// `-x`: ignored files too.
    pub ignored: bool,
    /// `-e <pattern>` exclusions (gitignore syntax).
    pub excludes: &'a [&'a str],
}

/// Result of a `--no-ff` merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// The merge succeeded; `head` is HEAD afterwards (unchanged when the
    /// revision was already merged).
    Merged { head: String },
    /// The merge stopped on conflicts in `paths` (sorted); the merge is left
    /// in progress for the caller to abort.
    Conflict { paths: Vec<String> },
}

/// One `git worktree list --porcelain -z` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    /// HEAD commit; `None` for a bare entry.
    pub head: Option<String>,
    /// Short branch name (`wt/agent-x`, without `refs/heads/`); `None` when detached.
    pub branch: Option<String>,
    pub prunable: bool,
}

#[async_trait::async_trait]
pub trait Git: Send + Sync + 'static {
    // ---- repository ----
    /// `git init --initial-branch=<branch> <root>`
    async fn init(&self, root: &Path, initial_branch: &str) -> GitResult<()>;
    /// `git rev-parse --path-format=absolute --git-common-dir` (absolute).
    async fn common_dir(&self, root: &Path) -> GitResult<PathBuf>;
    /// `git rev-parse --show-toplevel`
    async fn top_level(&self, root: &Path) -> GitResult<PathBuf>;

    // ---- read ----
    /// `git rev-parse HEAD`
    async fn head(&self, root: &Path) -> GitResult<String>;
    /// `git rev-parse --verify --quiet <rev>^{commit}`. `Ok(None)` when `rev`
    /// names nothing (exit 1, no output).
    async fn resolve(&self, root: &Path, rev: &str) -> GitResult<Option<String>>;
    /// `git rev-parse --abbrev-ref HEAD`; `Ok(None)` on a detached HEAD.
    async fn current_branch(&self, root: &Path) -> GitResult<Option<String>>;
    /// `git rev-parse -q --verify MERGE_HEAD` succeeded.
    async fn merge_in_progress(&self, root: &Path) -> GitResult<bool>;
    /// `git status --porcelain -z` plus `-uall` (All) or
    /// `--untracked-files=normal` (Normal). Entries in git's order.
    async fn status(&self, root: &Path, untracked: Untracked) -> GitResult<Vec<StatusEntry>>;
    /// `git diff --numstat <base> <tip>`: raw stdout, untrimmed (phase3 parses it).
    async fn diff_numstat(&self, root: &Path, base: &str, tip: &str) -> GitResult<String>;
    /// `git diff --name-only <base> <tip>`: the paths, in git's order.
    async fn diff_names(&self, root: &Path, base: &str, tip: &str) -> GitResult<Vec<String>>;
    /// `git merge-base <a> <b>`; `Ok(None)` when they share no commit (exit 1).
    async fn merge_base(&self, root: &Path, a: &str, b: &str) -> GitResult<Option<String>>;
    /// `git merge-base --is-ancestor <ancestor> <descendant>` (exit 0 / 1).
    async fn is_ancestor(&self, root: &Path, ancestor: &str, descendant: &str) -> GitResult<bool>;
    /// `git rev-list --count <from>..<to>`
    async fn count_commits(&self, root: &Path, from: &str, to: &str) -> GitResult<u64>;
    /// `git log -1 --format=%s <rev>`
    async fn subject(&self, root: &Path, rev: &str) -> GitResult<String>;
    /// `git for-each-ref --format=%(refname)%00%(objectname) <prefix>`:
    /// `(full ref name, sha)` sorted by ref name.
    async fn refs(&self, root: &Path, prefix: &str) -> GitResult<Vec<(String, String)>>;
    /// `git worktree list --porcelain -z`: the main worktree first.
    async fn worktrees(&self, root: &Path) -> GitResult<Vec<WorktreeEntry>>;

    // ---- write ----
    /// `git add -- <paths>`; an empty slice is `git add -A`.
    async fn stage(&self, root: &Path, paths: &[&str]) -> GitResult<()>;
    /// `git reset -- <paths>`
    async fn unstage(&self, root: &Path, paths: &[&str]) -> GitResult<()>;
    /// `git commit -m <message>`, then `rev-parse HEAD`; returns the new HEAD.
    async fn commit(&self, root: &Path, message: &str) -> GitResult<String>;
    /// `git merge --no-ff --no-edit <rev> -m <message>`. On failure:
    /// `git diff --name-only --diff-filter=U`; non-empty → `Conflict` (merge
    /// left in progress), empty → `Err(Failed)` of the merge itself.
    /// On success: `rev-parse HEAD` → `Merged { head }`.
    async fn merge_no_ff(&self, root: &Path, rev: &str, message: &str) -> GitResult<MergeOutcome>;
    /// `git merge --ff-only <rev>`
    async fn merge_ff_only(&self, root: &Path, rev: &str) -> GitResult<()>;
    /// `git merge --abort`
    async fn merge_abort(&self, root: &Path) -> GitResult<()>;
    /// `git reset --merge`
    async fn reset_merge(&self, root: &Path) -> GitResult<()>;
    /// `git reset --hard [<rev>]`
    async fn reset_hard(&self, root: &Path, rev: Option<&str>) -> GitResult<()>;
    /// `git clean -ffd[x] [-e <pattern>]…`
    async fn clean(&self, root: &Path, mode: Clean<'_>) -> GitResult<()>;
    /// `git switch --detach [<rev>]`
    async fn switch_detach(&self, root: &Path, rev: Option<&str>) -> GitResult<()>;
    /// `git switch -c <branch>`
    async fn switch_create(&self, root: &Path, branch: &str) -> GitResult<()>;
    /// `git checkout -B <branch> [<rev>]`
    async fn checkout_reset_branch(&self, root: &Path, branch: &str, rev: Option<&str>) -> GitResult<()>;
    /// `git branch -d <branch>` (`force`: `-D`)
    async fn branch_delete(&self, root: &Path, branch: &str, force: bool) -> GitResult<()>;
    /// `git update-ref <name> <sha> [<old>]`
    async fn update_ref(&self, root: &Path, name: &str, sha: &str, old: Option<&str>) -> GitResult<()>;
    /// `git update-ref -d <name> [<old>]`
    async fn delete_ref(&self, root: &Path, name: &str, old: Option<&str>) -> GitResult<()>;
    /// `git worktree add -b <branch> <path> <base>` or, without a branch,
    /// `git worktree add --detach <path> <base>`; `root` is the main checkout.
    async fn worktree_add(&self, root: &Path, path: &Path, new_branch: Option<&str>, base: &str) -> GitResult<()>;
    /// `git worktree remove --force <path>`
    async fn worktree_remove(&self, root: &Path, path: &Path) -> GitResult<()>;
    /// `git worktree prune`
    async fn worktree_prune(&self, root: &Path) -> GitResult<()>;

    // ---- passthrough ----
    /// `git <args>` in `root`, exactly like `phase3::git`: the raw `Output`
    /// whatever the exit code. For everything the fake does not model:
    /// bundles, fetch, `apply -R`, `revert`, unified diffs, `diff --stat`,
    /// `log --oneline`, `diff-tree`, `for-each-ref` with `ahead-behind`,
    /// bare-repo commands. `FakeGit` answers only stubbed prefixes (3.5).
    async fn run(&self, root: &Path, args: &[&str]) -> GitResult<std::process::Output>;
}

/// The production implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct CliGit;

/// A shared handle to [`CliGit`] for options structs.
pub fn cli_git() -> Arc<dyn Git> { Arc::new(CliGit) }
```

34 typed methods + `run`. `Failed` keeps `args` so a caller that builds its own
diagnostic (`team/merge.rs:437`) can keep doing so.

### 2.2 `CliGit`

- One private helper `async fn output(root, args) -> GitResult<Output>` builds
  the command with a new `pub(crate) fn tokio_git_command(root: &Path, args:
  &[&str]) -> tokio::process::Command` in `src/project/git_ops.rs` (that file
  is already in `WINDOWS_CFG_FILES`; it adds `CREATE_NO_WINDOW`, `current_dir`,
  and nothing else). `git_seam.rs` therefore has no `cfg(windows)` and needs no
  policy entry. A spawn error → `Spawn`.
- `value(root, args) -> GitResult<String>`: success → trimmed stdout; failure →
  `Failed { args, code, stderr, stdout }`.
- Each typed method runs exactly the argument vector in its doc comment —
  today's vectors. Two harmonisations, both behaviour-neutral:
  - `merge_no_ff` uses `merge --no-ff --no-edit <rev> -m <msg>` for both
    callers (team merge had no `--no-edit`; with no terminal git never opens an
    editor, so it changes only the diagnostic text).
  - `status` always passes `-z` and parses NUL records (today `status_entries`
    already does; the other callers only test emptiness or quote the text,
    which `StatusEntry::line` reproduces; paths with special characters are no
    longer C-quoted in messages).
- `resolve` maps exit 1 with empty stdout to `Ok(None)`; any other failure is
  `Err`. `merge_base` maps exit 1 to `Ok(None)`. `is_ancestor` maps 0 → true,
  1 → false, else `Err`. `merge_in_progress` maps success → true, any failure
  with exit code 1 → false.
- `common_dir` uses `--path-format=absolute` (needs git ≥ 2.31; Mnemo already
  requires that for `hooks.rs:407`). Callers that joined a relative answer to
  the root just use the absolute path.
- `current_branch` returns `None` when stdout is `HEAD`.
- `worktrees` parses `-z` records (`worktree <path>`, `HEAD <sha>`, `branch
  refs/heads/<b>`, `detached`, `bare`, `prunable …`), reusing the existing
  parser logic of `worktrees.rs` `registered_worktrees` /
  `deletion.rs` `worktree_list_paths`.
- `run` = `phase3::git` semantics: `Ok(Output)` for any exit code.

### 2.3 Injection

Never a global. The handle travels on the options structs that already exist
and is cloned into every component that runs git.

| Component | How it gets `git` |
|---|---|
| `TeamRuntimeOptions` (`team.rs:361`) | new field `pub git: Arc<dyn Git>` |
| `TeamRuntime` (`team.rs:438`) | new field `git: Arc<dyn Git>` set in `open`; accessor `pub(crate) fn git(&self) -> &Arc<dyn Git>` |
| `RemoteWorkers::new` (`team.rs:766`) | new last parameter `git: Arc<dyn Git>` → field `git` |
| `LeadRuntimeOptions` (`runtime.rs:58`) | new field `pub git: Arc<dyn Git>`; `LeadRuntime` stores it and passes `git: runtime.git.clone()` into `TeamRuntimeOptions` at `runtime.rs:478` |
| `src/app/worktrees.rs` | every git-running `pub` function gets a first parameter `git: &dyn Git`; `current_branch` becomes `pub async fn current_branch(git: &dyn Git, main_root: &Path)` |
| `phase3` helpers | `tip`, `require_clean`, `require_clean_lead`, `uncommitted_files`, `uncommitted_lead_files`, `changed_paths`, `docs_only_change`, `review_lane`, `merge_diff_stats` get a first parameter `git: &dyn Git` |
| team free functions that take a root (`merge_tip`, `registered_checkouts`, `restore_checkout`, `diff_text`, `remote.rs` `git_value`, …) | first parameter `git: &dyn Git`; methods use `&*self.git` |
| `RepoHost` (`src/remote/repo.rs:320`) | field `git: Arc<dyn Git>`; `RepoHost::new(home, slots)` keeps its signature and uses `cli_git()`; new `RepoHost::with_git(home, slots, git)` |
| production construction sites | `cli_git()`: `ipc.rs`, `laya_settings.rs`, `mcp_server.rs`, `runtime.rs`, `backlog.rs`; views pass `&CliGit` |

Production always passes `CliGit`. The fake is only constructed in
`#[cfg(test)]` code.

---

## 3. The fake

### 3.1 Where

`src-tauri/src/mnemo2/git_fake/` behind `#[cfg(test)] mod git_fake;` in
`src-tauri/src/mnemo2/mod.rs`:
`mod.rs` (the model and the `Git` impl), `ignore.rs` (the gitignore subset),
`contract_tests.rs` (section 5). It is test-only, so it needs no feature and no
`cfg(windows)`. New dev-dependency of `mnemo-app`: `similar = "3"` (already in
`Cargo.lock` through `mnemo`, so nothing is downloaded); `glob` and `sha2` are
already dependencies.

### 3.2 Data model

```rust
pub(crate) struct FakeGit {
    state: std::sync::Mutex<FakeState>,   // never held across an .await
}

struct FakeState {
    repos: Vec<Repo>,
    /// Every typed call, in order: (method name, canonical root). Tests can
    /// assert on it; `calls_to("merge_no_ff")` etc.
    calls: Vec<(&'static str, PathBuf)>,
    /// Injected failures: the next call of `op` under `root` returns `error`.
    failures: Vec<(&'static str, PathBuf, GitError)>,
    /// Canned answers for `run`: (args prefix, Output).
    stubs: Vec<(Vec<String>, std::process::Output)>,
    next_commit: u64,
}

struct Repo {
    main: PathBuf,                     // canonical main checkout
    common_dir: PathBuf,               // <main>/.fakegit (a real directory: info/exclude lives here)
    commits: BTreeMap<String, Commit>, // sha -> commit
    refs: BTreeMap<String, String>,    // "refs/heads/main" -> sha; also refs/mnemo/...
    worktrees: Vec<Worktree>,          // [0] is the main checkout
}

struct Commit {
    parents: Vec<String>,
    tree: Tree,
    message: String,
    seq: u64,                          // creation order, for deterministic walks
}

type Tree = BTreeMap<String, Arc<[u8]>>; // repo-relative '/' path -> file bytes

struct Worktree {
    path: PathBuf,                     // canonical
    head: Head,
    index: Tree,                       // the staging area
    merge_head: Option<String>,        // set by a conflicting merge until abort
    conflict_paths: Vec<String>,
}

enum Head { Branch(String), Detached(String) } // branch = short name; Unborn = Branch with no ref
```

- **Shas** are 40 hex characters: `format!("fa{:038x}", next_commit)`. They are
  unique per `FakeGit`, recognisable in messages, and resolve by any unique
  prefix of ≥ 4 characters.
- **Working trees are real directories.** The fake reads and writes the files
  in each worktree path with `std::fs`; tests and the code under test edit
  files exactly as today. A worktree's `.git` is a **tripwire file**:
  `gitdir: <main>/.fakegit/not-a-repository` (that path never exists).
  `Workspace::root_is_git_repo` accepts a `.git` file, so `Engine::start(…
  require_git: true)` still passes, and a stray real `git` in a fake checkout
  dies with `fatal: not a git repository: …` instead of walking up into the
  Mnemo checkout that holds `target/` (test temp folders live under `target/`
  via `.cargo/config.toml` `TMP`). The fake never reports `.git` or `.fakegit`.
- **Root lookup:** a call's `root` is canonicalised (`dunce::canonicalize`);
  its worktree is the registered worktree with the longest path prefix of it;
  no match → `GitError::Failed` with `fatal: not a git repository`.

### 3.3 Semantics per operation

| Method | Fake behaviour |
|---|---|
| `init` | Creates the directory, `.fakegit/info/`, the tripwire `.git` file; one main worktree on `Head::Branch(initial_branch)` with no ref (unborn). |
| `common_dir` | `<main>/.fakegit`. |
| `top_level` | The worktree path. |
| `head` | Sha of HEAD; unborn → `Failed`. |
| `resolve` | Grammar: 40-hex sha; hex prefix ≥ 4 (unique); `HEAD`; `MERGE_HEAD`; `refs/…` full name; a short branch name (`refs/heads/<x>`); suffixes `^`, `^1`, `^2`, `^{commit}` (repeatable). Well-formed but unknown → `Ok(None)`. Anything else (`~`, `@{…}`, `:path`, ranges) → `Unsupported`. |
| `current_branch` | Branch name, or `None` when detached. |
| `merge_in_progress` | `merge_head.is_some()`. |
| `status` | Walk the worktree (skip `.git`, `.fakegit`, ignored paths — 3.4). For each path: X = index vs HEAD tree (`A`, `M`, `D`, space), Y = disk vs index (`M`, `D`, space); untracked = on disk, not in index → `??`. `Untracked::Normal` collapses a directory with no tracked file under it to one `dir/` entry. A subdirectory holding a `.git` entry (a nested checkout) is one untracked `dir/` entry in both modes, as git does. Sorted by path bytes. No rename detection. During a conflict the conflicted paths are `UU`. |
| `diff_numstat` | Changed paths of `tree(base)` vs `tree(tip)`, sorted. Per path `added\tdeleted\tpath`: line counts from `similar::TextDiff::from_lines` (Myers; equal to git's for the small files tests use); a blob with a NUL in its first 8000 bytes is binary → `-\t-\tpath`. **Exact renames** (a deleted and an added path with identical bytes) print `0\t0\t<rename>` with git's compression `pfx{old => new}sfx` (common directory prefix and suffix); partial-similarity renames are not modelled (they show as delete + add). |
| `diff_names` | The changed paths of the same comparison (a rename lists its new path). |
| `merge_base` | Common ancestors of `a` and `b`, minus any that is an ancestor of another; exactly one → it; none → `Ok(None)`; several (criss-cross) → `Unsupported`. |
| `is_ancestor` | Reachability over `parents`. |
| `count_commits` | `|ancestors(to) \ ancestors(from)|` (both inclusive of the endpoint). |
| `subject` | First line of the message. |
| `refs` | Refs whose name starts with `prefix`, sorted. |
| `worktrees` | Main first, then linked in path order; `prunable` = the directory is gone. |
| `stage` | Each path: on disk and not ignored → index gets its bytes; missing → removed from the index; ignored → `Failed` (git refuses ignored paths). Empty slice → index = every non-ignored file on disk. |
| `unstage` | Each path: index entry = HEAD tree's entry, or removed. |
| `commit` | Index equal to HEAD tree → `Failed` (`nothing to commit`). Else a commit with parent HEAD (none when unborn); the branch ref (or detached HEAD) moves; returns the sha. Commits during a conflict → `Unsupported`. |
| `merge_no_ff` | Refuses (`Unsupported`) when tracked files are dirty. `o` = resolve(rev). `o` already reachable from HEAD → `Merged { head }` unchanged. Otherwise 3-way per path over base = merge_base: take the side that changed, equal changes merge clean; both changed differently (or modify/delete) → `Conflict { paths }`, worktree and index untouched, `merge_head = o`, `conflict_paths` set. Clean → a commit with parents `[HEAD, o]`, message as given, tree written to disk and index. A fast-forwardable merge still creates the merge commit (`--no-ff`). |
| `merge_ff_only` | HEAD reachable from `o` → move the branch to `o`, write the tree; else `Failed` (`Not possible to fast-forward`). |
| `merge_abort`, `reset_merge` | No merge in progress → `Failed`; else clear `merge_head` and `conflict_paths` (the fake never wrote conflict markers). |
| `reset_hard` | HEAD (branch ref or detached) → rev; index = its tree; on disk every path tracked before or after is rewritten or deleted; untracked files stay. |
| `clean` | Deletes untracked files that are not ignored; with `ignored` also ignored files, except paths matching an `excludes` pattern; then removes directories left without files, bottom-up (never the worktree root, never a directory holding a tracked file or an excluded path). |
| `switch_detach` | HEAD → `Detached(rev or HEAD)`; when the commit changes, tracked files are rewritten (dirty tracked files → `Unsupported`). |
| `switch_create` | Existing branch → `Failed`; else `refs/heads/<b>` = HEAD and `Head::Branch(b)`. |
| `checkout_reset_branch` | `refs/heads/<b>` = rev or HEAD (created or reset), `Head::Branch(b)`, tree written (dirty tracked → `Unsupported`). |
| `branch_delete` | Missing → `Failed`. Checked out in any worktree → `Failed` (`used by worktree`). `force == false` and not reachable from the current worktree's HEAD → `Failed` (`not fully merged`). Else the ref goes. |
| `update_ref`, `delete_ref` | `old` given and not equal to the current value → `Failed`; else set / remove. |
| `worktree_add` | Path exists and is not empty, or is registered → `Failed`; `new_branch` exists → `Failed`. Creates the directory, the tripwire `.git`, writes `tree(base)`, index = tree, registers it on `Branch(new_branch)` (ref created at base) or `Detached(base)`. |
| `worktree_remove` | Main worktree → `Failed`; else deletes the directory recursively and unregisters it. |
| `worktree_prune` | Unregisters every linked worktree whose directory is gone. |
| `run` | The first stub whose args prefix matches → its `Output`; none → `Unsupported { op: "run", detail: args.join(" ") }`. |

Every method first checks `failures`; a match is removed and returned. Every
method records itself in `calls`.

### 3.4 Ignore rules (`ignore.rs`)

The fake honours the root `.gitignore` of each worktree, `<common_dir>/info/exclude`
(where `worktrees::ensure_screenshot_exclude` writes), and `clean`'s `excludes`.
Supported pattern forms, matched with `glob::Pattern` (`require_literal_separator:
true`): blank lines and `#` comments; a trailing `/` (directories only, and
everything below); a leading `/` or a `/` in the middle (anchored to the root);
no `/` (matches the basename at any depth); `*`, `?`, `[…]`; `**/` prefix and
`/**` suffix. `!` negation and nested `.gitignore` files are `Unsupported`
(the call that meets one fails loudly). Every pattern Mnemo's fixtures use today
is covered: `.worktrees/`, `.coding/`, `.coding/memory.db*`, `.coding/logs/`,
`.coding/plans/stack.json`, `/target/`, `node_modules/`,
`/.coding/codegraph.db*`, `.coding/browser/screenshots/`.

### 3.5 Building state without git

Synchronous builder methods, so the existing synchronous fixtures can call them:

```rust
impl FakeGit {
    pub(crate) fn new() -> Arc<Self>;
    /// `init` + write `files` + stage all + commit `message`; returns the sha.
    pub(crate) fn seed(&self, root: &Path, branch: &str, message: &str, files: &[(&str, &str)]) -> String;
    /// Write `files` (creating directories) into `checkout`, stage exactly
    /// them, commit; returns the sha. Replaces `run_git add` + `run_git commit`.
    pub(crate) fn commit_files(&self, checkout: &Path, message: &str, files: &[(&str, &str)]) -> String;
    /// Delete `paths` in `checkout`, stage, commit; returns the sha.
    pub(crate) fn commit_removals(&self, checkout: &Path, message: &str, paths: &[&str]) -> String;
    /// `switch -c` / `switch <existing>` without the async API.
    pub(crate) fn create_branch(&self, root: &Path, branch: &str);
    pub(crate) fn checkout_branch(&self, root: &Path, branch: &str);
    /// Synchronous `head`.
    pub(crate) fn tip(&self, root: &Path) -> String;
    /// The next `op` call under `root` fails with `error` (e.g. an
    /// `index.lock` failure, without racing a real git).
    pub(crate) fn fail_next(&self, op: &'static str, root: &Path, error: GitError);
    /// Answer `run(args…)` calls whose args start with `prefix`.
    pub(crate) fn stub_run(&self, prefix: &[&str], stdout: &str);
    /// The recorded calls of `op`.
    pub(crate) fn calls_to(&self, op: &str) -> Vec<PathBuf>;
}
```

`Arc<FakeGit>` coerces to `Arc<dyn Git>` for the options structs.

### 3.6 `TestGit`: one fixture API for both tiers

`src-tauri/src/mnemo2/test_git.rs` (`#[cfg(test)]`), used by `team/tests.rs` and
`runtime/tests.rs`:

```rust
pub(crate) enum TestGit { Real, Fake(Arc<FakeGit>) }
impl TestGit {
    pub(crate) fn fake() -> Self;                         // TestGit::Fake(FakeGit::new())
    pub(crate) fn handle(&self) -> Arc<dyn Git>;          // cli_git() or the fake
    /// Real: init -b, config user.name/email, write files, add, commit
    /// (today's init_git). Fake: FakeGit::seed.
    pub(crate) fn init(&self, root: &Path, branch: &str, files: &[(&str, &str)]);
    pub(crate) fn commit_files(&self, checkout: &Path, message: &str, files: &[(&str, &str)]) -> String;
    pub(crate) fn create_branch(&self, root: &Path, branch: &str);
    pub(crate) fn tip(&self, root: &Path) -> String;
    /// `status --porcelain -uall` text (today's runtime `git_status`).
    pub(crate) fn status_text(&self, root: &Path) -> String;
    /// A raw real git command; panics "real-git tier only" on Fake.
    pub(crate) fn real(&self, root: &Path, args: &[&str]);
    /// The fake; panics on Real.
    pub(crate) fn as_fake(&self) -> &FakeGit;
}
```

Converting a test is then: build `TestGit::fake()` where it builds
`TestGit::Real`, and replace any remaining raw `run_git` with a `TestGit`
method.

---

## 4. Test groups and tiers

Counts are from a static pass over the two suites: each test's fixture call
graph, weighted by the spawns per helper (`init_git` 5, `run_git` 1, a pool
provision ≈ 8, `TeamRuntime::open` ≈ 2, a merge ≈ 12, a review ≈ 4, a check
run ≈ 4). They are estimates (±20 %); remote tests are undercounted (their
repos are built in `remote_testkit.rs`).

### 4.1 Default suite (fake) — `team/tests.rs`

| Group (fixture family) | Tests | Est. spawns | Tier |
|---|---|---|---|
| Agent workers: `agent_fixture*`, `agent_watch_fixture`, `auto_finished_agent`, `handed_back_agent`, `restart_with_agent`, `usage_limited_failed_worker`, `stopped_pool_worker` | ≈104 | ≈2 760 | fake |
| Routing, nudges, drift, tiers: `routing_fixture*`, `nudge_fixture*`, `hard_step_nudge_fixture`, `scope_reading_nudge_fixture`, `drift_fixture*`, `report_streak_team` | ≈84 | ≈2 540 | fake |
| Check bookkeeping: `check_run_fixture`, `worker_check_fixture`, `paths_skip_fixture`, `docs_skip_fixture` | ≈28 | ≈1 470 | fake (tests that run the agent's real `run_checks` tool stay real) |
| Review state, findings, lanes, merge gates: `review_fixture`, `review_fix_fixture`, `lane_fixture`, `repeated_finding_fixture`, `mergeable_with_audits` | ≈19 | ≈570 | fake |
| Direct tests (no family fixture) on notices, finish handling, plan ticks, ledger, merge bookkeeping | ≈111 | ≈1 180 | fake |
| **Total fake** | **≈346** | **≈8 520** | |

Of the 346, ≈97 spawn no git today (ledger, schema, text tests); they need no
conversion.

### 4.2 Real-git tier — `team/tests.rs`

| Group | Rule | Tests | Est. spawns | Gated? |
|---|---|---|---|---|
| R1 proofs | uses `proof_fixture`, `proof_fixture_with_change`, `scripted_proof_fixture`, `RealProofs`, or its name has `proof`/`prove`/`mutat`/`mutant` | 33 | ≈1 540 | yes |
| R2 remote | uses `remote_session_rig` / `remote_testkit` / `Rig`, or its name starts `remote_`/has `host` | 38 | ≈150 + rig | yes |
| R3 deletion and cleanup | uses `delete_workers`, `preview_deletion*`, `assert_detached_pool_can_be_deleted`, `retry_leftover_cleanups`, `schedule_trash_sweep`, or its name has `delet`/`trash`/`cleanup`/`leftover`/`stuck_checkout`/`half_removed`/`sweep` | 33 | ≈920 | yes |
| R4 conflicts and merge train | name has `conflict` or `train`, or calls the merge-train API | ≥2 | ≈90 | yes |
| R5 pool lifecycle | uses `trim_idle_pools` / `release_idle_checkouts`, or its name has `pool`/`worktree_claim`/`detached` | 17 | ≈640 | yes |
| R6 integrate, revert, reconstruct | calls `.integrate(` / `revert_merge`, or its name has `integrat`/`revert`/`reconstruct`/`git_evidence` | 8 | ≈210 | yes |
| **Total real** | | **≈131** | **≈3 550** | |

Module tests of `team/proof.rs` (39), `team/remote.rs` (25) and
`team/placement.rs` (13) are real-git tier and gated too.

### 4.3 `runtime/tests.rs` (104)

| Group | Tests | Est. spawns | Tier |
|---|---|---|---|
| Fake candidates (`open_git_team*`, `open_stub_team*`, `open_git_lead`, `commit_worker_file`, `mergeable_worker`, `dispatch_usage_under_model`, direct) | ≈91 | ≈2 250 | fake |
| R3 deletion (`deleting_a_worker_*`, `merge_detaches_the_live_session_before_worktree_cleanup`, …) | 5 | ≈170 | real, gated |
| R4 conflicts (`restart_aborts_an_interrupted_conflict_and_keeps_the_branch`, `recovery_preserves_unrelated_lead_changes_during_a_conflict`) | 2 | ≈100 | real, gated |
| R6 revert / reconstruct (`restart_reconstructs_a_completed_merge_from_git_evidence`, `merge_requires_tip_checks_and_supports_local_revert`, `merge_ticks_and_closes_the_plan_then_a_revert_reopens_it`, …) | 5 | ≈320 | real, gated |
| R2 remote (`worker_events_stay_out_of_the_lead_stream_and_host_tools`) | 1 | ≈30 | real, gated |

### 4.4 Stays in the default run with real git

- Contract tests (section 5): 13 tests, ≈150 spawns, small repos.
- `src/app/worktrees.rs` tests (32) and `src/remote/repo.rs` tests (10): in the
  `mnemo` lib binary, not the slow one; they are the pool and node semantics.
- The view modules' own tests (`git_view.rs` 10, `workbench.rs` 17,
  `files_view.rs` 8, `quality.rs` 8, `phase3.rs` git tests).
- A **smoke set** of six real end-to-end team tests, left un-ignored so every
  run still drives real git through the runtime:
  `two_live_workers_get_different_pool_checkouts`,
  `a_merged_workers_pool_is_reused_by_the_next_dispatch`,
  `a_merge_conflict_halts_with_the_conflicted_files_named`,
  `merge_deletes_the_merged_branch_and_keeps_the_work`,
  `red_outcome_records_a_passed_check_and_notice`,
  `restart_reconstructs_a_completed_merge_from_git_evidence`.

### 4.5 The gate

The real-git tier gets `#[ignore = "real-git tier: the gated git check runs it"]`
and runs in a new check command:

```
cargo test --workspace --lib -- --ignored mnemo2::
```

- `--workspace --lib` reuses the default run's build (same feature
  unification, nothing rebuilt). `mnemo2::` selects the `mnemo_app` module tree
  only; the `mnemo` lib's 26 existing `#[ignore]` tests (headless Chromium and
  the like) never match it (`mnemo2_mcp::` does not either).
- `[paths]` entry — the modules whose change can break git behaviour:
  `src/app/worktrees.rs`, `src/project/git_ops.rs`, `src/project/git_seam.rs`,
  `src/remote/**`, `src-tauri/src/mnemo2/phase3.rs`,
  `src-tauri/src/mnemo2/git_fake/**`, `src-tauri/src/mnemo2/team/merge.rs`,
  `team/integrate.rs`, `team/control.rs`, `team/proof.rs`, `team/proving.rs`,
  `team/remote.rs`, `team/remote_testkit.rs`, `team/placement.rs`,
  `team/deletion.rs`, `team/spawn.rs`, `src-tauri/src/mnemo2/team.rs`,
  `Cargo.toml`, `Cargo.lock`. The lead's own run and the merge train run it
  always (existing `[paths]` rule).
- `[regression] command` becomes `cargo test --workspace -- {name}
  --include-ignored`, so a regression test in the real-git tier really runs
  (today `ran = "{name} ... "` would also match `… ignored`).
- Mutation runs (`cargo mutants`) run the default suite only; a mutant in a git
  module that only gated tests catch is reported missed. Accepted: the lead
  can still run the gated command.

---

## 5. Contract tests

`src-tauri/src/mnemo2/git_fake/contract_tests.rs`. Each scenario is one
`async fn(git: &dyn Git, root: &Path) -> Observed` that drives **only trait
methods and `std::fs`**, and runs twice: on `CliGit` in a fresh temp repo (plus
`git config user.name/email` through `std::process::Command`, the only raw git in
the module) and on a fresh `FakeGit`. `Observed` is a `Vec<(String, String)>` of
labelled facts. Shas are normalised: every sha a scenario gets back from
`commit` / `merge_no_ff` / `head` is recorded under a label (`c1`, `c2`, …) and
every later sha is printed as its label, so real and fake compare equal. Errors
compare by kind only (`Ok` / `Failed` / `None`), never by message.
`Unsupported` from the fake fails the test.

| Test | Pins |
|---|---|
| `contract_commit_head_subject_resolve` | `init`, `commit`, `head`, `subject`; `resolve` of `HEAD`, branch, `refs/heads/x`, full sha, 7-char prefix, `^1`, `^{commit}`; unknown branch → `None` |
| `contract_status_codes` | clean; ` M`; `M `; `A `; ` D`; `D ` (staged delete); `??`; `MM`; order |
| `contract_status_untracked_modes` | untracked dir in `Normal` (`dir/`) vs `All` (each file); nested checkout dir |
| `contract_status_ignores` | root `.gitignore` forms (`dir/`, `*.log`, `/target/`, `a/b.txt`, `prefix*`, `**/x`), `info/exclude` via `common_dir`, ignored file never listed |
| `contract_stage_unstage_commit` | path-limited `stage`, `stage(&[])` (= `add -A`), `unstage`, commit of only staged paths, empty commit → `Failed` |
| `contract_numstat_and_names` | add, delete, insert/delete/replace lines, binary file, exact rename with and without a common directory, several files in order; `diff_names` of the same |
| `contract_ancestry` | `merge_base` linear and across a merge, `is_ancestor` both ways, `count_commits` both ways |
| `contract_refs` | `refs(prefix)` order, `update_ref` with matching / mismatching `old`, `delete_ref` |
| `contract_branches` | `current_branch` on a branch and detached, `switch_create` on an existing name → `Failed`, `switch_detach`, `checkout_reset_branch`, `branch_delete` merged / unmerged `-d` → `Failed` / `-D` / checked out elsewhere → `Failed` |
| `contract_worktrees` | `worktree_add` with a branch and detached, `worktrees()` (main first, then as a set), `top_level` from a subdirectory, `common_dir` equal for main and linked, `worktree_add` onto an existing path → `Failed`, `worktree_remove`, `prunable` after deleting the folder, `worktree_prune` |
| `contract_merges` | disjoint `merge_no_ff` → `Merged`, merged tree on disk, `resolve("HEAD^2")` is the merged tip; fast-forwardable → still a merge commit; already merged → `Merged` with head unchanged; conflicting → `Conflict{paths}`, `merge_in_progress` true, `merge_abort` → clean status, head unchanged, `merge_in_progress` false; `merge_ff_only` ok and → `Failed` |
| `contract_reset_and_clean` | `reset_hard` to an older commit (tracked restored, untracked kept), `clean` plain (untracked gone, ignored kept), `clean` with `ignored` + excludes `/target/`, `node_modules/` (nested), `/.coding/codegraph.db*` (kept) |
| `fake_checkout_is_not_a_real_repository` | real `git status` in a fake-initialised root fails with `not a git repository`, and `git -C <parent> status` of the enclosing checkout is unchanged (the tripwire) |

Every typed method the fake implements appears in at least one contract test;
step 3's done list checks that. A later change that teaches the fake something
new adds its contract assertion in the same change.

---

## 6. Implementation steps

Rules for every step: the crate denies warnings; macOS must build (no new
`cfg(windows)` outside `WINDOWS_CFG_FILES`); fixtures go under `target/` (the
default `tempfile::tempdir()` already does, via `.cargo/config.toml`); never set
`CARGO_TARGET_DIR`, never delete `target/`; run only the targeted tests named in
the step (Mnemo's check run runs the full suite); the suite stays green after
each step. Step order is by dependency, then by payoff.

### Step 1 — Gate the real-git tier

**Files:** `src-tauri/src/mnemo2/team/tests.rs`, `src-tauri/src/mnemo2/runtime/tests.rs`,
`src-tauri/src/mnemo2/team/proof.rs`, `team/remote.rs`, `team/placement.rs`
(their `mod tests`), `.coding/checks.toml`.

**Do:**
1. Add `#[ignore = "real-git tier: the gated git check runs it"]` under the
   `#[tokio::test]` / `#[test]` line of every test in groups R1–R6 (rules in
   4.2 and 4.3), and of every test in the `mod tests` of `team/proof.rs`,
   `team/remote.rs`, `team/placement.rs`. Apply a rule through the test's
   fixture: a test is R-something when it, or a helper it calls, matches.
2. Leave the six smoke tests of 4.4 un-ignored.
3. `.coding/checks.toml`: append the command
   `cargo test --workspace --lib -- --ignored mnemo2::` to `commands`, add its
   `[paths]` entry (4.5) with a comment above it in the file's style, and
   change `[regression] command` to `cargo test --workspace -- {name} --include-ignored`.

**Tests converted:** none; ≈144 tests leave the default run.

**Verify:** `cargo test -p mnemo-app --features mnemo2 --lib -- --ignored --list mnemo2::`
lists exactly the ignored set (no `mnemo` lib test);
`cargo test -p mnemo-app --features mnemo2 --lib -- --ignored mnemo2::team::tests::a_merge_conflict`
style spot runs of 3 ignored tests pass. Do not run the whole gated command.

**Expected saving:** ≈4 200 spawns ≈ 270 s of the default run (more with the
remote rig and proof seams' 4–5 s waits).

**Done:**
- [ ] every R1–R6 test and every `proof.rs` / `remote.rs` / `placement.rs`
      module test carries the `ignore` reason; the smoke six do not
- [ ] `--list` output counted and pasted into the commit message
- [ ] `checks.toml` has the command, the `[paths]` entry and the new
      regression command
- [ ] `cargo clippy -p mnemo-app --features mnemo2 --all-targets` clean

### Step 2 — The seam and `CliGit`

**Files:** new `src/project/git_seam.rs`; `src/project/mod.rs`
(`pub mod git_seam;`); `src/project/git_ops.rs` (add `tokio_git_command`).

**Do:** write section 2.1 exactly (types, trait, `CliGit`, `cli_git`), with
`CliGit` per 2.2. Doc comment on each method names its git command (copy from
2.1). Tests in `git_seam.rs` `mod tests` on temp repos (real git): status
parsing of a rename and a path with a space; `worktrees()` on a repo with one
linked worktree; `merge_no_ff` conflict → `Conflict` with the path and a merge
in progress; `resolve` of an unknown name → `None`; `GitError::Failed` display
equals `phase3::git_error`'s format for the same output.

**Tests converted:** none. **Saving:** none (enabler).

**Verify:** `cargo test -p mnemo --lib project::git_seam`; `cargo clippy -p mnemo --all-targets`.

**Done:**
- [ ] all 34 typed methods + `run` implemented with today's argument vectors
- [ ] `git_seam.rs` contains no `cfg(windows)`; `tokio_git_command` lives in `git_ops.rs`
- [ ] the five seam tests pass; clippy clean

### Step 3 — `FakeGit` and the contract tests

**Files:** new `src-tauri/src/mnemo2/git_fake/mod.rs`, `ignore.rs`,
`contract_tests.rs`; the `mnemo2` module declarations (`#[cfg(test)] mod
git_fake;`); `src-tauri/Cargo.toml` (`[dev-dependencies] similar = "3"`).

**Do:** implement sections 3.2–3.5 and all 13 contract tests of section 5.
Keep the state lock out of every `.await` (the fake's methods are synchronous
bodies inside `async fn`). Put the sha-label normaliser and the
`run_real` / `run_fake` scenario runners at the top of `contract_tests.rs`.

**Tests converted:** none; adds 13 contract tests + fake unit tests (ignore
patterns, `pfx{old => new}sfx` rename formatting, resolve grammar).

**Saving:** none (enabler).

**Verify:** `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::git_fake`.

**Done:**
- [ ] every typed method is exercised by at least one contract test (list the
      method → test mapping in a comment at the top of `contract_tests.rs`)
- [ ] `fake_checkout_is_not_a_real_repository` passes
- [ ] `Unsupported` is returned (not a silent default) for every input 3.3
      says is unsupported, each with a unit test
- [ ] clippy clean for `mnemo-app --features mnemo2 --all-targets`

### Step 4 — Inject `git` into the runtimes

**Files:** `src-tauri/src/mnemo2/team.rs`, `team/remote.rs` (`RemoteWorkers`),
`runtime.rs`, `ipc.rs`, `laya_settings.rs`, `mcp_server.rs`, `backlog.rs`, every
test site that builds `TeamRuntimeOptions` / `LeadRuntimeOptions`
(`runtime/tests.rs` 22 + 2, `runtime/trace_tests.rs`, `team/tests.rs` 4,
`team/placement.rs`, `team/remote.rs`, `team/remote_testkit.rs`), and
`src-tauri/mnemo2-app/tests/remote_agent_e2e.rs`, `remote_team_e2e.rs`.

**Do:** add the fields and accessor of 2.3 (`TeamRuntimeOptions.git`,
`TeamRuntime.git` + `pub(crate) fn git(&self) -> &Arc<dyn Git>`,
`RemoteWorkers::new(…, git)`, `LeadRuntimeOptions.git`, `LeadRuntime` field,
`runtime.rs:478` passes it on). Every construction site passes
`mnemo::project::git_seam::cli_git()`. No call site uses the handle yet.

**Tests converted:** none. **Saving:** none.

**Verify:** `cargo clippy --workspace --all-targets`;
`cargo clippy -p mnemo2-app --features slow-e2e --all-targets` (the e2e
targets build only with the feature); `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team::tests::two_live_workers`.

**Done:**
- [ ] the field is required (no `Option`, no `Default`) on both options structs
- [ ] every literal compiles with `cli_git()`; both clippy runs clean

### Step 5 — `worktrees.rs` through the seam

**Files:** `src/app/worktrees.rs`; callers `team/spawn.rs`, `team.rs`
(`601`, `608`, `656`), `team/merge.rs`, `team/deletion.rs`, `team/control.rs`,
`team/dispatch.rs`, `team/integrate.rs`, `team/audit.rs`, `team/check_run.rs`,
`workbench.rs`.

**Do:**
1. Every `pub` function that runs git gets `git: &dyn Git` first:
   `current_branch` (now `async`), `provision_agent_worktree`,
   `remove_worktree_only`, `remove_agent_worktree`, `rollback_agent_worktree`,
   `provision_pool_checkout`, `trim_pool_checkouts`, `provision_agent_checkout`,
   `ensure_pool_checkout_registered`, `fast_forward_checkout`,
   `merge_branch_into_checkout`, `commits_missing`, `release_pool_checkout`,
   `discard_and_release_pool_checkout`, `rollback_agent_checkout`, and
   `pub(crate) ensure_screenshot_exclude`.
2. The private `_impl` helpers become `async fn` taking `git: &dyn Git`; drop
   the `tokio::task::spawn_blocking` wrappers whose only blocking work was
   git; `std::fs` calls stay inline.
3. Map each `git_raw` call to the trait (inventory 1.1/1.2):
   `rev-parse --verify X^{commit}` → `resolve` (`None` →
   `Err(format!("git rev-parse --verify {rev} failed: unknown revision"))`;
   grep the `worktrees.rs` tests for asserted error text first and keep it);
   `rev-parse --abbrev-ref HEAD` → `current_branch`; `status --porcelain[ -uall]`
   → `status(Untracked::Normal | All)` + `is_empty()`; `worktree add -b` →
   `worktree_add(Some(branch))`; `worktree prune` / `remove --force` →
   `worktree_prune` / `worktree_remove`; `worktree list` → `worktrees()`;
   `--git-common-dir` → `common_dir`; `--show-toplevel` → `top_level`;
   `switch --detach [X]` → `switch_detach`; `switch -c` → `switch_create`;
   `clean -ffdx -e …` → `clean(Clean { ignored: true, excludes: &["/target/",
   "node_modules/", "/.coding/codegraph.db*"] })`; `clean -ffd` →
   `clean(Clean { ignored: false, excludes: &[] })`; `reset --hard` →
   `reset_hard(None)`; `rev-list --count A..B` → `count_commits(A, B)`;
   `merge --ff-only` → `merge_ff_only`; `merge --no-ff --no-edit -m` +
   conflict probe + abort → `merge_no_ff` then, on `Conflict`, `merge_abort`
   (keep `Ok(Err(paths))`); `update-ref -d refs/heads/B old` →
   `delete_ref(…, Some(old))`; `rev-parse HEAD` → `head`.
4. Callers pass `&*self.git` (team) or `&CliGit` (`workbench.rs`).
5. `worktrees.rs` tests pass `&CliGit` and keep real git (they are the pool
   semantics); keep their sync `git_raw` setup calls.

**Tests converted:** none. **Saving:** none yet (the pool chain now goes
through the handle, which steps 11+ swap for the fake).

**Verify:** `cargo test -p mnemo --lib app::worktrees`;
`cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team::tests::two_live_workers_get_different_pool_checkouts mnemo2::team::tests::a_merged_workers_pool_is_reused_by_the_next_dispatch`;
clippy for both crates.

**Done:**
- [ ] `worktrees.rs` has no `git_raw` outside `mod tests`
- [ ] no `spawn_blocking` left whose closure only ran git
- [ ] the targeted tests pass; clippy clean

### Step 6 — `phase3` helpers through the seam

**Files:** `src-tauri/src/mnemo2/phase3.rs` and every caller listed in 1.1
under tip, status and diff (team modules, `workbench.rs`, tests that call
`phase3::tip` etc. — `team/tests.rs` ≈44 sites, `runtime/tests.rs` ≈9).

**Do:**
1. Signatures: `tip(git, root)`, `require_clean(git, root, label)`,
   `require_clean_lead(git, root, label)`, `uncommitted_files(git, root)`,
   `uncommitted_lead_files(git, root)`, `changed_paths(git, root, base, tip)`,
   `docs_only_change(git, root, base, tip)`, `review_lane(git, root, base, tip,
   risk)`, `merge_diff_stats(git, root, commit)`; `git: &dyn Git` first.
2. Bodies: `tip` → `git.head`; `require_clean` → `git.status(root,
   Untracked::Normal)` empty; `status_entries` → `git.status(root,
   Untracked::All)` mapped to `(path, orig_path)`; `changed_paths` →
   `git.diff_numstat` + the existing `parse_changed_paths`;
   `merge_diff_stats` → `git.diff_numstat(root, &format!("{commit}^1"), commit)`
   + `parse_numstat`.
3. `phase3::git`, `git_value`, `git_error`, `content_tree` stay (views and
   passthrough).
4. Callers: team code passes `&*self.git` (methods) or a `git` parameter it
   already has; tests pass `&**team.git()` or `&CliGit`; views pass `&CliGit`.

**Tests converted:** none. **Saving:** none.

**Verify:** `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::phase3`;
the two step-5 team tests; clippy.

**Done:**
- [ ] the nine helpers take `git: &dyn Git`; no helper spawns git directly
- [ ] `phase3` tests green; clippy clean

### Step 7 — Team modules through the seam, part 1 (merge, review, dispatch)

**Files:** `team/merge.rs`, `team/control.rs`, `team/integrate.rs`,
`team/review.rs`, `team/dispatch.rs`, `team/spawn.rs`, `team/pump.rs`,
`team/agent_watch.rs`, `team.rs` (`1618`, `1644`), `team/audit.rs`.

**Do:** replace every `phase3::git` / `phase3::git_value` in these files with
the trait via `self.git` (free functions get `git: &dyn Git`):

| Site | Becomes |
|---|---|
| `merge.rs:317` `merge_tip` | `git.merge_no_ff(root, tip, message)`; callers at `:420`–`:480` handle `Conflict` (abort with `merge_abort`, keep today's state handling and diagnostics) and `Err` |
| `merge.rs:441`, `control.rs:1714` | `merge_in_progress` |
| `merge.rs:455`, `control.rs:1761` | `merge_abort`; `control.rs:1731` → `reset_merge` |
| `merge.rs:150` | `branch_delete(.., false)` |
| `merge.rs:202`, `control.rs:1697`, `agent_watch.rs:1442`, `audit.rs:654` | `status(.., Untracked::All / Normal)` |
| `merge.rs:396`, `control.rs:1716`, `dispatch.rs:1180`, `integrate.rs:74`, `review.rs:110`, `:147` | `resolve` (`None` → today's error text) |
| `merge.rs:776`, `:784` | `is_ancestor` |
| `merge.rs:792`, `:798` (revert) | `run` (passthrough; real-git tier) |
| `control.rs:1690` | `current_branch` |
| `dispatch.rs:1138`, `:1194` | `subject` |
| `review.rs:168`, `audit.rs:111` | `merge_base` (`None` → today's error) |
| `review.rs:552`, `:560`/`:568`/`:574`, `:565` | `stage`, `unstage`, `commit` |
| `team.rs:1618` | `refs("refs/mnemo/remote/")`; `team.rs:1644` → `delete_ref(.., None)` |
| `audit.rs:114`, `:117`, `:121` | `run` (passthrough; fake tests stub them) |

**Tests converted:** none. **Saving:** none.

**Verify:** the smoke tests `merge_deletes_the_merged_branch_and_keeps_the_work`,
`a_merge_conflict_halts_with_the_conflicted_files_named`; 5 ungated tests from
`team/tests.rs` whose names contain `review_fix`, `merge_gate`, `audit`; clippy.

**Done:**
- [ ] no `phase3::git(` / `phase3::git_value(` left in the listed files outside tests
- [ ] diagnostics text of merge failures unchanged except the added `--no-edit`
- [ ] targeted tests green; clippy clean

### Step 8 — Team modules through the seam, part 2 (checks, proofs, deletion)

**Files:** `team/check_run.rs`, `team/proving.rs`, `team/proof.rs`,
`team/deletion.rs`.

**Do:**

| Site | Becomes |
|---|---|
| `check_run.rs:377` | `merge_base`; `:1053` (`diff-tree`) → `run` |
| `proving.rs:521`, `:1462`, `:1641` | `head`; `:1130`, `:1465` → `status(All)`; `:842`, `:1010`, `:1235`, `:1269` → `merge_base`; `:1239` → `diff_names`; `:1610` `diff_text` → `run` |
| `proof.rs:593`–`:614` `restore_checkout` | `reset_hard(Some(tip))`, `clean(ignored: false)`, `head`, `status(All)` |
| `proof.rs:1476`/`:1482`, `:1720`/`:1726`, `:1792`/`:1793` | `head`, `status(All)` |
| `proof.rs:1527`, `:1744` | `merge_base`; `:1528`, `:1746` diffs → `run` |
| `proof.rs` `RestoreGuard::run_git`, `restore_now` | unchanged (1.4) — add a comment saying why |
| `deletion.rs:63`, `:735` | `resolve`; `:129` → `run` (ahead-behind format) keeping today's fallback; `:176` → `worktrees()`; `:205` → `status(Normal)`; `:219` → `current_branch`; `:749` → `status(All)`; `:1160` → `count_commits`; `:1201` → `branch_delete(.., true)`; `:1263` → `worktree_prune` |

`proof::run_red_check` / mutation entry points get `git: &dyn Git` through
`ProveRequest` / `MutateRequest` (add a field `git: Arc<dyn Git>`; `RealProofs`
uses it; scripted runners ignore it).

**Tests converted:** none. **Saving:** none.

**Verify:** `red_outcome_records_a_passed_check_and_notice` (smoke);
`cargo test -p mnemo-app --features mnemo2 --lib -- --ignored mnemo2::team::proof::tests::dropped_proof`;
two ungated check-run tests; clippy.

**Done:**
- [ ] no `phase3::git(` / `git_value(` left in the four files outside tests and the guard
- [ ] targeted tests green; clippy clean

### Step 9 — Remote through the seam, and the policy test

**Files:** `team/remote.rs`, `src/remote/repo.rs`, `src/remote/node.rs` (only
`RepoHost::new` stays), `tests/integration/policy.rs`.

**Do:**
1. `team/remote.rs`: delete its private `git_value`; `RemoteWorkers` uses
   `self.git`: `:842` → `delete_ref`, `:856` → `update_ref(.., None)`, `:863`
   bundle create → `run` (check exit like today), `:1141` → `status(Normal)`,
   `:1149` → `current_branch`, `:1151` → `checkout_reset_branch(.., None)`,
   `:1153` → `reset_hard(Some(tip))`, `:1222`/`:1225` → `run`, `:1248`, `:1396`
   → `head`.
2. `RepoHost`: field `git`, `new` uses `cli_git()`, add `with_git`; its private
   `git()` becomes `self.git.run(…)` mapping non-zero exit to the same
   `RemoteError::internal` text `git_raw` produced.
3. Policy test `team_git_goes_through_the_seam` in `tests/integration/policy.rs`:
   under `src-tauri/src/mnemo2/team/` and `src/app/worktrees.rs`, outside
   `#[cfg(test)]` modules and test files, forbid `phase3::git(`,
   `git_value(`, `git_raw(`, `Command::new("git")`; allow-list
   `team/proof.rs` (the guard) with its reason, in the style of
   `WINDOWS_CFG_FILES`.

**Tests converted:** none. **Saving:** none.

**Verify:** `cargo test -p mnemo --lib remote::repo`;
`cargo test --test integration policy`; one ignored remote test by name with
`--ignored`; clippy (workspace and slow-e2e).

**Done:**
- [ ] policy test passes and fails when a `phase3::git(` is added to a team file (try it, then revert)
- [ ] targeted tests green; clippy clean

### Step 10 — `TestGit` fixtures (all still real)

**Files:** new `src-tauri/src/mnemo2/test_git.rs` (`#[cfg(test)]`, module
declared next to `git_fake`); `team/tests.rs`, `runtime/tests.rs`.

**Do:**
1. Implement 3.6. `TestGit::Real::init` reproduces each suite's `init_git`
   (team: `README.md` + `.gitignore` `".worktrees/\n.coding/\n"`; runtime: its
   longer `.gitignore`) — keep the two seeds as two `const`s passed as `files`.
2. Leaf helpers take `git: &TestGit` as their first parameter: `init_git`,
   `open_test_team`, `open_test_team_with_config`, `make_worker_reviewable`,
   `ready_to_merge`, `side_branch`, `lead_commit` (team); `init_git`,
   `open_git_team`, `open_git_team_with_pricing`, `open_git_team_slots`,
   `open_git_team_spawns`, `open_git_lead`, `open_stub_team*`,
   `commit_worker_file`, `mergeable_worker`, `branch_exists`, `git_status`
   (runtime). They build the options with `git.handle()` and replace raw
   `run_git` add/commit pairs with `git.commit_files`.
3. Family fixtures (`agent_fixture*`, `routing_fixture*`, `nudge_fixture*`,
   `check_run_fixture`, `review_fixture`, … — every helper in 4.1) create
   `let git = TestGit::Real;` internally and return it as an extra last tuple
   element (or a struct field where they return a struct).
4. Direct tests pass `&TestGit::Real`.

**Tests converted:** none (all `Real`). **Saving:** none.

**Verify:** 10 tests across both suites by name (two per family), clippy.

**Done:**
- [ ] `run_git(` remains only in real-tier tests and inside `TestGit::Real`
- [ ] no behaviour change: the targeted tests green; clippy clean

### Step 11 — Convert the agent-worker family to the fake

**Files:** `team/tests.rs` (the fixtures `agent_fixture`, `agent_fixture_with_effort`,
`agent_fixture_with_settings`, `agent_watch_fixture`, `auto_finished_agent`,
`handed_back_agent`, `restart_with_agent`, `usage_limited_failed_worker`,
`stopped_pool_worker`, and their tests); `git_fake` only if a gap appears.

**Do:** in each fixture switch `TestGit::Real` → `TestGit::fake()`. Run the
family; for each failure:
- `Unsupported` from a typed method the test needs → teach the fake, and add
  the matching contract assertion in the same change;
- `Unsupported` from `run` (a passthrough op) → `git.as_fake().stub_run(…)`
  in that test if the output is backdrop, else keep that one test on
  `TestGit::Real` and list it in the commit message;
- a raw `run_git` left in a test body → the `TestGit` method.

**Tests converted:** ≈104. **Saving:** ≈2 760 spawns ≈ 180 s.

**Verify:** `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team::tests::agent mnemo2::team::tests::hand`
(the family by name filters), timed before and after; the contract tests.

**Done:**
- [ ] every test of the listed fixtures runs on the fake, or is named in the commit as kept real with the reason
- [ ] `FakeGit` gaps closed with contract assertions
- [ ] family wall time before / after in the commit message

### Step 12 — Convert routing, nudges, drift and tiers

**Files:** `team/tests.rs` (`routing_fixture`, `routing_fixture_with`,
`nudge_fixture`, `nudge_fixture_with`, `nudge_fixture_with_classifier`,
`hard_step_nudge_fixture`, `scope_reading_nudge_fixture`, `drift_fixture_with`,
`drift_fixture_with_step`, `report_streak_team`, and their tests).

**Do:** as step 11.

**Tests converted:** ≈84. **Saving:** ≈2 540 spawns ≈ 165 s.

**Verify:** the family by name filters (`rout`, `nudge`, `drift`, `streak`, `tier`), timed before/after.

**Done:** as step 11.

### Step 13 — Convert `runtime/tests.rs`

**Files:** `runtime/tests.rs` (all non-gated tests), `runtime/trace_tests.rs`.

**Do:** as step 11, per helper (`open_git_team*`, `open_stub_team*`,
`open_git_lead`, then direct tests). `LeadRuntimeOptions.git` gets the
fake's handle; the team opened by the lead inherits it.

**Tests converted:** ≈91. **Saving:** ≈2 250 spawns ≈ 145 s.

**Verify:** `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::runtime`, timed before/after.

**Done:** as step 11.

### Step 14 — Convert check bookkeeping

**Files:** `team/tests.rs` (`check_run_fixture`, `worker_check_fixture`,
`paths_skip_fixture`, `docs_skip_fixture`, and their tests).

**Do:** as step 11. Check *commands* in these fixtures that are `git …`
(`git --version`, `git status`, `git rev-parse --verify refs/heads/nope`) run
as processes and would hit the tripwire: replace them with portable commands
of the same exit codes (`cargo --version` for success, a missing-file command
for failure — use what the existing non-git check tests already use). Tests
that run the agent's real `run_checks` tool (it calls `content_tree`) stay
real; list them.

**Tests converted:** ≈28. **Saving:** ≈1 470 spawns ≈ 95 s.

**Verify:** the family by name filters (`check`, `skip`), timed before/after.

**Done:** as step 11.

### Step 15 — Convert direct team tests and the review family

**Files:** `team/tests.rs` (tests in 4.1's "direct" row and the review family
`review_fixture`, `review_fix_fixture`, `lane_fixture`,
`repeated_finding_fixture`, `mergeable_with_audits`).

**Do:** as step 11, one `// --- section ---` of `team/tests.rs` at a time; a
direct test gets `let git = TestGit::fake();` and passes `&git` where it
passed `&TestGit::Real`. Skip ignored (real-tier) tests. If the section count
makes the diff too large for one worker, the lead splits this step at a
section boundary.

**Tests converted:** ≈130. **Saving:** ≈1 750 spawns ≈ 115 s.

**Verify:** each converted section by name filter, timed before/after.

**Done:** as step 11, plus: `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team::tests`
(the non-ignored tests of the suite) passes once at the end, and its wall time
goes in the commit message.

### Expected total

| After step | Default-run spawns removed (est.) | Binary time saved (est., 65 ms/spawn) |
|---|---|---|
| 1 | ≈4 200 | ≈270 s |
| 11 | +2 760 | +180 s |
| 12 | +2 540 | +165 s |
| 13 | +2 250 | +145 s |
| 14 | +1 470 | +95 s |
| 15 | +1 750 | +115 s |
| **Total** | **≈15 000** | **≈970 s** of ≈1135 s |

The git-timing flakes in team tests (`index.lock`, reconcile backoff, notice
budgets under load) leave the default run with the same steps: a fake call
takes microseconds and holds no file lock.

## 7. Open points for the lead

None block step 1. Two judgement calls the lead may override:

1. **Gating (step 1) before the seam.** It is independent of the fake and the
   cheapest large saving, so it is first. Merge-*logic* tests (merge gates,
   outcome rows, plan ticks on merge) are deliberately not gated: they move to
   the fake in step 15.
2. **The smoke set (4.4)** keeps six real end-to-end team tests in every run.
   Dropping it saves ≈200 spawns; keeping it means a broken real merge or pool
   reuse fails every check run, not only the gated one.
