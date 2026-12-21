The Claude Desktop Mnemo band stops showing up to three "◆ Lead · <plan> — step N/M" rows for open plans nobody works on. It lists only a running check, queued checks and workers, plus one closing line "◆ N plans waiting", and the status entry no longer counts waiting plans.

**Why.** The mnemo-workers mod (Claude Code mod at `mnemo2/claude-desktop-mod/mnemo-workers/`) draws a band above the prompt. `leadRows` in `hooks/register.tsx` adds one row per entry of `lead.steps` (at most `MAX_LEAD_STEPS = 3`): `- ◆ Lead · <plan title> — step 2/15`. These rows look like running agents, but they are only open plans whose next step nobody has started. With several open plans there are always three of them, and closing one only brings up the next. The person wants the band to list only what is really running or needs them.

**What changes (decided by the user):**
- Rows for a running check, queued checks and workers stay exactly as they are.
- The `Lead ·` step rows are replaced by ONE line at the very end of the band: `- ◆ 5 plans waiting`; `- ◆ 1 plan waiting` for one; no line for none.
- When only waiting plans are left (no shown worker, no running check, no queued check, no live rebuild), the band stays hidden.
- The status entry (`Mnemo ▶2 ◆1`) no longer counts waiting plans.

**Where the data comes from.** `summary_lead` in `src-tauri/src/mnemo2/mcp_server.rs` (~line 2330) builds the `lead` object of the read-only `/lead/summary` answer (`mnemo2-mcp team-summary --json`). Its `steps` list is each open plan's first unfinished step that no live worker holds (`lead_plan_step`), cut to `SUMMARY_LEAD_STEPS = 5`. So `steps.length` is wrong past five plans. The summary gains `lead.waiting_plans`: the full number of such plans. `steps` keeps its shape and its cap of five, so mods that still render step rows keep working.

**Compatibility.** An older Mnemo2 sends no `waiting_plans`: the band falls back to `lead.steps.length`. A summary with no `lead` at all (a very old Mnemo2) behaves exactly as today (no waiting line).

**Constraints.**
- Do NOT restart, rebuild-and-restart or reinstall the running Mnemo2, and do not run `npm run rebuild:mnemo2`, `claude plugin install` or `claude plugin update`: another project is using the running Mnemo2 right now.
- The mod's files are embedded in the app with `include_str!` (`WORKERS_MOD_FILES` in `src-tauri/src/mnemo2/claude_code.rs`), so a mod change also needs `cargo test --workspace -- claude_code::tests` to pass. Do not edit `claude_code.rs`.
- The mod's version in `.claude-plugin/plugin.json` goes from `0.3.0` to `0.4.0` so Claude Code picks up the change on its next update.

**Verification commands** (checkout root): `cargo test --workspace --no-fail-fast`, `cargo clippy --workspace --all-targets`, `npm test --workspace mnemo2`, `npm run check --workspace mnemo2`; for the mod also `claude plugin validate mnemo2/claude-desktop-mod/mnemo-workers` (the known ICON_MISSING warning is fine) and `claude plugin test mnemo2/claude-desktop-mod/mnemo-workers` (not in checks.toml: report them as run, with their pass counts). While iterating on Rust: `cargo test -p mnemo-app --features mnemo2 --lib summary_lead`.
