## Decisions

- 2026-12-29: added step 5 (Integration check) because steps 1 and 3 ran in parallel
- 2026-12-29: Step 2: the merge-notice test for "A merge notice leads with the board outcome" (`src-tauri/src/mnemo2/runtime/tests.rs`, around the `close_at = notice.find("is closed")` assertion) keeps its "The close is visible" scenario by merging a Markdown-only change, which closes at the merge. Add one test, `a_merge_notice_shows_the_lead_check_wait_first`: the last step of a plan that merged a Rust change, with checks configured and a 600-character review summary. Its notice's first 500 characters must hold the step's done line, the cannot-close line naming the missing lead check, and the line saying Mnemo started the lead check.

## Interfaces

- 2026-12-29: `src/app/team_ledger.rs` and `src/app/plan_board.rs` — step 1 owns them and defines `CloseEvidence`, `TeamLedger::close_evidence` (default body), `LeadCheckPass`, `ClosingVerification`, `CLOSING_VERIFICATION_MIN_CHARS`, `PlanBoard::record_lead_check`, `PlanBoard::record_closing_verification` and `PlanBoard::awaits_lead_check` with the exact signatures in the plan context; step 2 only calls them.
- 2026-12-29: `plan_step_done` arguments after step 1: `plan_id` (required), `step` (optional when `closing_verification` is given), `note`, `closing_verification` (string, at least 40 characters). Step 3 documents exactly this.
- 2026-12-29: The four refusal reasons and the `## Close gates` report lines in the plan context are exact strings shared by steps 1, 2 (test assertions) and 3 (docs).
- 2026-12-29: `agent.md`, `docs/REVIEW-POLICY.md` and `mnemo2/plugin/skills/**` belong to step 3 alone. Steps 1 and 2 name them only in their "Don't touch" lists and must not change them. Steps 1 and 2 own every `.rs` file they name, and step 3 changes no `.rs` file.
