**6a: Docs and the lead skill no longer promise Laya**

Intent: no user-facing or lead-facing text says that Mnemo has a Laya classifier. The lead picks the tier. `tier: "auto"` uses the kNN routing hint over past finished steps, and the fallback tier when no hint clears. Routing modes now only show or hide the hint line.

Common:
- Find text with Mnemo's search / search_read first. Use `git grep -in laya` for the final exact-string check.
- Edit Markdown only. Do not touch any .rs, .ts or .svelte file, any file under .coding/, or the openspec specs; the plan close merges those.
- Keep each file's existing style: short sentences, plain words, no marketing.
- Never run `cargo fmt --all`.

Behaviour to describe (it is already implemented; describe it, don't invent):
- Dispatch: an explicit tier always runs as given. With `tier: "auto"`, Mnemo runs on the tier that similar finished steps ended on (a kNN vote over `~/.mnemo/laya/training/dispatch_routing.jsonl`). It uses that tier only when at least `knn_min_rows` (30) labelled steps exist and the top tier's share is at least `knn_min_share` (0.80). Otherwise it runs on `fallback_tier`, or on `high` for a `review_risk` "high" dispatch or a bug_fixing plan.
- When a cleared hint disagrees with the lead's explicit tier and the routing mode is not `off`, the dispatch result shows one line, `Routing hint: past similar steps finished at <tier> (share <s>); you chose <tier>.`. The worker still runs at the lead's tier.
- `[routing] mode` in mnemo2.toml keeps the values `off|shadow|suggest|auto`. `off` hides the hint line; every other mode shows it. Every dispatch, in every mode, is logged to dispatch_routing.jsonl. Escalation notices and auto escalation are unchanged: auto mode still switches a failing worker up itself, and the other modes send advice. Settings > Tiers shows a "Routing hint" block: "Learned from N finished steps; hints start at 30" and a Show/Hide choice.
- `team_route_fix` with tier `auto` keeps the worker's current tier.
- The escalation nudge text starts with `Routing nudge:` (it was `Laya nudge:`). The "Laya reads <id>'s step as <tier>..." notice no longer exists.
- On start, Mnemo deletes the old Laya download (`~/.mnemo/laya/{bin,venv,hf,markers}` and leftovers), the retired training files and `~/.mnemo/run/laya`. It keeps `laya/training/dispatch_routing.jsonl` and `learnings_imports.json`. Old `[general.laya]` and `[general.routing]` tables in config.toml are ignored and dropped on the next save. That lands in step 5d; describe it as current behaviour.

Files and edits:
1. README.md:
   - :41: the Tiers row says the lead picks each worker's tier, and `auto` uses a hint learned from past finished steps.
   - :81: the Dispatch step drops "(Laya can choose in Auto mode)". Say instead that the lead picks the tier, or passes `auto` to use the learned hint.
   - :144: delete the optional "Install Laya" setup item and renumber the list if it is numbered.
2. docs/FEATURES.md :50: replace the Laya bullet with one bullet on the routing hint, as above.
3. docs/CONFIGURATION.md:
   - :9: drop `[general.laya]` from the config.toml list.
   - :18: drop `laya/` from the shared-service lease dirs.
   - :22: `laya/training/` holds "the routing hint's log (dispatch_routing.jsonl) and the learnings import record".
   - :52-58: replace the whole "### Laya" section with a short "### Routing hint" section, or remove it if the routing section near :100-116 already covers it. Mention that old `[general.laya]`/`[general.routing]` tables are ignored and dropped on save, and that the old download is removed on start.
   - :66: keep the line, and add that `[general.laya]` and `[general.routing]` are ignored as a whole.
   - :104 comment: "the tier auto uses when no routing hint clears".
   - :114-116: rewrite the mode list. `off` hides the hint line. `shadow`, `suggest` and `auto` show it. `auto` additionally switches a failing worker up the ladder by itself. Every mode logs every dispatch.
4. mnemo2/plugin/skills/mnemo-lead/SKILL.md (embedded into the app by include_str!, so `cargo test --workspace` must still pass):
   - In "## Tiers" rules (:45), replace "or when Laya names a higher tier at about 0.75 confidence or more. A Laya answer below that is not a reason to move up." with: move up only when the spec leaves real decisions to the worker. A `Routing hint:` line in the dispatch result is advice from similar finished steps, not an order.
   - Add one rule bullet: `auto` runs the tier similar finished steps ended on when the routing hint clears, else the fallback tier. Prefer naming the tier yourself.
   - :144: `auto` keeps the worker's current tier (it no longer classifies the findings).
   - :185: "Audits are never routed by the routing hint, and their switches are not training data."
   - :200: "Routing nudge: ..." instead of "Laya nudge: ...".
   - :205: delete the "Laya reads <id>'s step as <tier>..." bullet.
   - Check the "Escalation notices" section: "With routing off you get no notice" stays true only if the code still gates nudges on mode Off. It does (the strike nudge is gated on `nudges && mode != Off`), so keep it.
5. PLAN.md: historical design notes. Do NOT rewrite history. Add one short note at the top of each Laya-specific section or bullet (:328, :959, :1343-1417): "(Removed 2026-12: Laya is no longer part of Mnemo; see CHANGELOG.)". Change nothing else.
6. CHANGELOG.md, under `## [Unreleased]`: add a `### Removed` section (create it after `### Added`), plus one `### Changed` bullet:
   - Removed: the Laya classifier and everything it drove (local laya-serve download, hosted Jev mode, Laya settings and check, memory auto-typing, tool-choice steering, failure triage, per-turn model routing, the drift nudge). On start Mnemo deletes the old `~/.mnemo/laya` download and `~/.mnemo/run/laya`, and keeps the routing log. Old `[general.laya]` and `[general.routing]` config tables are ignored and dropped on the next save.
   - Changed: the lead picks each worker's tier. `tier: "auto"` uses a hint learned from past finished steps (kNN), else the fallback tier. Settings > Tiers shows the Routing hint block. Every dispatch is logged in every routing mode.

Done checklist:
- `git grep -in laya -- README.md docs mnemo2/plugin` prints nothing.
- In CHANGELOG.md, only historical entries and the new Removed bullet mention Laya.
- In PLAN.md, every remaining Laya mention sits under a "(Removed 2026-12 ...)" note.
- `cargo test -p mnemo-app --features mnemo2 --lib claude_code` passes (the skill is embedded), then `cargo test --workspace --no-fail-fast`.

Don't touch: any source file, .coding/, the openspec specs, the other skills, and files of the parallel step 5b (src/headless/*, src/host/brain.rs, tests/integration/headless*.rs).
