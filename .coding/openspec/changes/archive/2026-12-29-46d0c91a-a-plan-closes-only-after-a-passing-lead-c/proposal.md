Make two closing gates real in Mnemo2's plan close. G9: every implementation and bug_fixing plan that merged a non-Markdown worker change needs a passing lead check (worker-scope plus lead-scope commands) recorded at a tip that holds exactly its current merges. G10: while an external lead is attached, such a plan also needs the lead's recorded closing verification, made after its latest merge. Each refusal says what is missing and which call supplies it.

Why. Two closing gates the user assumed were enforced are not. (G9) A lead check (`team_run_checks` with no `worker_id`) is the only run of the lead-scope commands in `.coding/checks.toml`; in this repo they are the slow e2e suites (`cargo test -p mnemo2-app --features slow-e2e ...`, its clippy) and the kernel example build. Today it is required only through the "Integration check" step that `PlanBoard::ensure_integration_step` appends when steps ran in parallel (requirement "A passing lead check ticks the Integration check step" in `.coding/openspec/specs/plan-board/spec.md`). A plan whose steps ran one after another closes without ever running the lead scope. (G10) `agent.md`, `<!-- mnemo:team -->` block, "Closing verification", says the lead re-verifies the user's scenarios end to end on the integrated tree before the plan closes and that passing tests alone do not close a plan. Nothing in code enforces it.

Design (decided; workers implement it as written).

- The close gates live in `PlanBoard::try_close` (`src/app/plan_board.rs`), next to the bug_fixing gate, the knowledge nudge and the drift gate. They run after the team review PASS and the bug_fixing gate and BEFORE the knowledge nudge and the drift gate. Both gate reasons are collected into one `CloseOutcome::Blocked { reasons }`, so one refusal lists everything missing.
- The board cannot run Git, so the team side answers through the existing seam `TeamLedger` (`src/app/team_ledger.rs`): a new method `close_evidence(plan_id) -> CloseEvidence` whose default body returns `CloseEvidence::default()` (no merges, so every gate is exempt — a ledger that tracks no merges has no close evidence, like the `merge_commits` default). Test fakes and the kernel stay unchanged, and step 1 changes nothing in Mnemo2 until step 2 makes the Mnemo2 ledgers (`src-tauri/src/mnemo2/ledger.rs`: `LeadTeamLedger`, `RecordsLedger`) answer it from the worker records and the repository.
- Evidence is stored durably on the plan's board row (`BoardEntry` in `board.json`), never in memory: `lead_check: Option<LeadCheckPass>` and `closing_verification: Option<ClosingVerification>`, each carrying the merge commits it was made on. A gate is satisfied only when the stored merges equal the plan's current landed merges as a set (sort and dedup both sides). A later merge or a revert therefore makes the record stale. Old `board.json` rows load with both fields `None` (serde default).
- Who must pass which gate (exemptions are checked in this order; the first that applies is the reason):
  1. kind `research` → both exempt: "research plans are exempt".
  2. no landed merge (`evidence.merges` empty) → both exempt: "the plan merged no worker change".
  3. `evidence.docs_only` → both exempt: "every merge of this plan changed Markdown files only".
  4. G9 only: `!evidence.lead_check_configured` → "no lead-check command is configured in .coding/checks.toml".
  5. G10 only: no external lead attached (`PlanBoard::external_lead_attached`, the flag the knowledge nudge uses) → "no external lead is attached". The in-app lead follows agent.md by prompt.
  Kinds `implementation` and `bug_fixing` are otherwise gated.
- Exact refusal reasons (tests match them; `{n}` is the number of current merges, `{tip}` the first 8 characters of the recorded tip):
  - G9, nothing recorded: `no passing lead check covers this plan's {n} merge(s) yet: run team_run_checks with no worker_id (Mnemo starts it itself after the merge that leaves only the lead check missing); its pass is recorded here and the close is retried`
  - G9, stale: `the passing lead check recorded at {tip} does not hold the plan's current {n} merge(s): run team_run_checks with no worker_id again`
  - G10, nothing recorded: `no closing verification is recorded: re-run the user's scenarios and the plan's acceptance scenarios end to end on the integrated tree, then call plan_step_done with plan_id and closing_verification saying what you exercised and what you saw (passing tests alone are not a verification)`
  - G10, stale: `the closing verification was recorded before the latest merge: verify the integrated tree again and record it with plan_step_done closing_verification`
- The recorded lead check and closing verification are execution state, like progress notes: a worker's brief never carries them.
- When the gates pass, `try_close` appends a `## Close gates` section to the review report before it is written, one bullet per gate: `- Lead check: passed at {tip} with all {n} merge(s) of this plan in it.` or `- Lead check: not required: {reason}.`, and `- Closing verification: {text}` or `- Closing verification: not required: {reason}.`
- G10 is recorded with `plan_step_done` (`src/app/tool/workflow/board.rs`), the one call that already tries the close: a new optional `closing_verification` string (at least `CLOSING_VERIFICATION_MIN_CHARS` = 40 characters after trimming and whitespace collapsing), and `step` becomes optional when `closing_verification` is given. `plan_update` is not extended: it does not try the close.
- G9 is recorded by Mnemo, never by the lead: after a passing lead check at tip T (`CheckCtx::run_lead` in `src-tauri/src/mnemo2/team/check_run.rs`), every open plan whose landed merges (at least one) are all ancestors of T gets `PlanBoard::record_lead_check(plan_id, T, merges)`. Then the existing Integration check tick runs, then every recorded plan whose steps are all done (and that the tick did not already try) gets one `try_close`, under the merge lock, with its close or cannot-close line in the lead check notice.
- Auto-start: the merge that leaves a plan with every step done except at most its Integration check step, whose close needs a lead check no record covers (`PlanBoard::awaits_lead_check`), starts the lead check, extending today's Integration-check auto-start (`TeamRuntime::start_integration_check`, `start_pending_integration_check`). A plan whose lead still holds an undone step of its own is not auto-started; the close refusal after `plan_step_done` names `team_run_checks`.
- Docs-only: every landed merge `m` of the plan satisfies `phase3::docs_only_change(git, root, "{m}^1", m) == Ok(true)` (the same Markdown-only test the documentation-only check skip uses). A Git error counts as not docs-only, so the gates apply.
- "Lead check configured": the lead audience of `.coding/checks.toml` is non-empty (`scoped(load_check_commands, load_check_scopes, CheckAudience::Lead)` in check_run.rs). Without it a lead check cannot start (`NO_CHECKS`), so G9 is exempt.
- This plan's own close runs under the Mnemo2 binary that is installed now, so its new gates do not apply to itself. Rebuilding Mnemo2 (`npm run rebuild:mnemo2`) affects other projects and needs the user's go-ahead; workers never run it.

Contracts shared by steps 1 and 2 (exact shapes):

```rust
// src/app/team_ledger.rs
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloseEvidence {
    /// The plan's landed merge commits, oldest first; reverted merges left out.
    pub merges: Vec<String>,
    /// At least one merge, and every one changed Markdown files only.
    pub docs_only: bool,
    /// `.coding/checks.toml` configures at least one lead-check command.
    pub lead_check_configured: bool,
}
// new TeamLedger method, default body (no evidence: every gate exempt):
async fn close_evidence(&self, _plan_id: &str) -> CloseEvidence {
    CloseEvidence::default()
}

// src/app/plan_board.rs
pub const CLOSING_VERIFICATION_MIN_CHARS: usize = 40;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadCheckPass { pub tip: String, pub merges: Vec<String>, pub at_ms: u64 }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosingVerification { pub text: String, pub merges: Vec<String>, pub at_ms: u64 }
impl PlanBoard {
    pub fn record_lead_check(&self, id: &str, tip: &str, merges: &[String]) -> Result<bool, String>;
    pub fn record_closing_verification(&self, id: &str, text: &str, merges: &[String]) -> Result<(), String>;
    pub fn awaits_lead_check(&self, id: &str, evidence: &CloseEvidence) -> bool;
}
```

Verification commands (run exactly as written, in the checkout root):
- `cargo test -p mnemo --lib app::plan_board`
- `cargo test -p mnemo --lib app::tool::workflow::board`
- `cargo test -p mnemo2-app --lib mnemo2::team::check_run`
- `cargo test -p mnemo2-app --lib mnemo2::ledger`
- `cargo test -p mnemo2-app --lib mnemo2::mcp_server`
- `cargo test -p mnemo2-app --lib mnemo2::runtime`
- `cargo clippy --workspace --all-targets`
- `cargo test --workspace --no-fail-fast` (Mnemo runs this and the other `.coding/checks.toml` commands on the tip; the lead runs the lead check).
