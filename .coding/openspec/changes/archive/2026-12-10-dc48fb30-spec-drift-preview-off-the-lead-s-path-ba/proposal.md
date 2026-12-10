plan_create and plan_update stop waiting on the spec drift model: the preview runs in the background and arrives as one lead notice. Each drift check reads only current spec text, splits long specs into parts it checks at the same time so it finishes, and every drift model call shows up in the trace with its own purpose and plan.

Why: on 2026-12-09 the FactoryGame lead reported that the spec drift preview was the bulk of its wait. Every plan_create/plan_update that carries spec changes runs the drift check synchronously, for up to 30 s per spec (DRIFT_PREVIEW_TIMEOUT). Each run found a different part of the problems, so one plan took three rounds. On data-editor's long spec the check did not finish ("the check did not finish in time"), so the close had to re-run it anyway. The user agreed (2026-12-10) to keep the drift check but take the preview off the lead's path.

Measured on Mnemo's own history (history_query):
- Close-time drift findings: of 55 plans with requirement changes, 10 had findings: 28 findings, 8 fixed (in 6 plans), 20 waived. Two of the waived ones quote Mnemo's own "Superseded during plan …" Decisions lines, which record old versions on purpose.
- The drift model calls are recorded UNATTRIBUTED (actor_kind NULL, purpose NULL): 79 calls between 2026-12-04 and 2026-12-09.
  - deepseek-flash: ~12k prompt tokens, ~7.8k reasoning tokens, avg 36 s, max 129 s.
  - deepseek-v4.1-flash on Ollama: avg 65 s, max 202 s.
  - reasoning_ms equals generation_ms, and a typical answer is `[]`.
- The prompt (`prompt()` in src/app/openspec/drift.rs:347) sends the WHOLE before-spec and the WHOLE after-spec. Plan-board's spec is 40 KB, so that is about 80 KB per call.

Design decisions:
1. **Background preview.** It is advisory and the close-time drift_gate stays the authority. When the PlanBoard has a notice sink wired (the Mnemo2 runtime wires one that sends a team lead notice), plan_create/plan_update return immediately with one line saying the check runs in the background. A notice follows only when it finds something or a spec did not finish. A newer preview for the same plan makes an older one deliver nothing. Without a sink (unit tests, the headless engine) the synchronous preview in the result stays exactly as today, so existing board tests keep passing. A background preview has nobody waiting, so it uses DRIFT_CALL_TIMEOUT (90 s), not DRIFT_PREVIEW_TIMEOUT. Notice keys must be unique per run: the lead notice loop drops a key it already delivered (src-tauri/src/mnemo2/runtime.rs ~1527 `notified.contains(&key)`).
2. **The model reads only current text.** Before the model sees a spec, the drift checker removes:
   - the `## History` and `## Removed Requirements` sections;
   - each requirement's `**History:**` list;
   - every line starting with `- Superseded during plan `.
   heuristic_items already skips History; it stays unchanged. Instead of the whole BEFORE spec, the prompt carries only the changed text: the blocks that differ between before and after.
3. **Long specs in parts.** A spec whose model view is longer than 12,000 characters is split at `## ` / `### ` headings into parts of at most 12,000 characters (a bigger block stays whole). One model call per part, all at the same time. A finding must still quote the merged spec verbatim (parse_items validates against input.after, unchanged).
4. **Traced drift calls.** Every drift model call goes through `LlmClient::complete_with_context` with `LlmRequestContext::system(TracePurpose::SpecDrift)` and `attribution.plan_id = Some(plan id)`. The new purpose's wire string is `spec_drift`; the Trace tab labels it "Spec drift check".

Out of scope: the reasoning effort the drift model runs at (trivial tier, "low"). The trace will show whether parts alone make calls fast enough.

Verification:
- `cargo test -p mnemo --lib app::openspec::drift`
- `cargo test -p mnemo --lib app::plan_board`
- `cargo test -p mnemo --lib app::tool::workflow::board`
- `cargo test -p mnemo --lib provider::trace`
- `cargo test -p mnemo-app --features mnemo2 --lib trace_view`
- `cargo test --workspace`
- `cargo clippy --workspace --all-targets`
- `npm test --workspace mnemo2`
- `npm run check --workspace mnemo2`

The crates deny warnings.
