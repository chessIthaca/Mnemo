Every requirement in .coding/openspec/specs states why it exists, which decisions shaped it and how it changed over time (date, plan, note, link to the archived change), maintained automatically when a plan closes. Specs exist for the main product areas that have none today, and the governed-files map names only real files.

WHY: the user found the specs "always very short" and wants them detailed, with decisions and revisions. Today:
- A requirement is a title, one SHALL paragraph and WHEN/THEN scenarios (src/openspec/spec.rs `Requirement {name, text, scenarios}`). It does not say why.
- A MODIFIED delta replaces the whole requirement (`Spec::replace_requirement`), so spec.md keeps no history. Old text survives only in the archive folders (.coding/openspec/changes/archive/<date>-<plan>-<slug>/), and nothing links a requirement to them. REMOVED requirements disappear without a trace.
- The archived design.md is the plan's Decisions/Interfaces log (src/app/openspec/archive.rs render_design), not design reasoning.
- Only 8 capabilities exist (about 52 KB in total; code-search was just added by plan f62b8b5b), against about 1,100 plans. Memory, search/indexing, Mission Control, checks/merge, remote workers, plans/board UI, config and more have no spec.
- .coding/openspec/config.yaml governed_files still lists deleted files (src/agent/failure_triage.rs, failure_triage_knn.rs, src-tauri/src/mnemo2/laya_settings.rs and others) and the team tests file that plan 7aecac3f is splitting into a hub plus topic files.
- plan_update has no spec_impact parameter, so steps added later that touch governed files cannot declare "no impact" (a known gap, noted on plan d834ee41).

FORMAT (decided). A requirement block in spec.md becomes:

### Requirement: <name>
<normative text: SHALL/MUST, unchanged rules>

**Why:** <one or more paragraphs: the problem this rule solves and the alternatives rejected>

**Decisions:**
- <one decision per line; may name a DECISION memory record by title>

**History:**
- 2026-12-03 · added · plan d834ee41 "Remove Laya from Mnemo…" · <one-line note> · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: ...

Rules:
- The three labelled blocks are optional, always in this order, and sit between the normative text and the first scenario.
- A label is a line starting with exactly `**Why:**`, `**Decisions:**` or `**History:**`.
- `Requirement.text` stays the normative part only, everything before the first label. So the SHALL check, the memory indexer and the Memory tab keep working unchanged.
- A spec without labels parses and renders byte-identically to today.
- History lines are kept as raw strings, newest last. The parser never interprets them.
- The ` · ` separator is U+00B7 with a space on each side.
- The archive link path is relative to the spec file: `../../changes/archive/<archive dir>/`.
- Removed requirements move to a `## Removed Requirements` section at the end of spec.md. It is a normal extra section, kept verbatim by the parser. Each entry is `### <name>`, then a line `Removed <date> by plan <id> "<title>": <reason> · [change](<link>)`, then that requirement's last Why and History blocks verbatim.
- At close, the archive also writes `specs/<capability>/previous.md` in the archive dir. It holds the verbatim pre-change blocks of every MODIFIED, REMOVED or RENAMED requirement, so every revision's old text is recoverable from the link.

DELTA INPUT (decided). The JSON requirement in `spec_deltas` (added/modified) gains three optional fields:
- `why` (string)
- `decisions` (array of strings)
- `change` (string): a one-line note for the History entry. It is not rendered elsewhere.

plan_create and plan_update refuse an added or modified requirement whose `why` is empty or shorter than 40 characters. The refusal names the requirement and asks for the reason it exists. Plans already on the board are not re-validated, and closing never requires `why`. On close:
- **added:** why/decisions come from the delta. History is one entry, "added", with the change note, or "added" when the note is empty.
- **modified:** why comes from the delta, or the old why when the delta's is empty. Decisions come from the delta, or the old ones when the delta's are empty. History is the old history plus "modified · <change or 'text and scenarios replaced'>".
- **renamed:** history gains "renamed · from <old name>".
- **removed:** the requirement moves to `## Removed Requirements` as above.

SHARED NAMES:
- `src/openspec/spec.rs`: `Requirement` gains `pub why: String`, `pub decisions: Vec<String>`, `pub history: Vec<String>` (`#[serde(skip)]`, never accepted from a delta) and `pub change: String`. `why`, `decisions` and `change` are `#[serde(default, skip_serializing_if = ...)]`.
- `src/openspec/delta.rs`: `pub struct Provenance { pub date: String, pub plan_id: String, pub plan_title: String, pub archive_link: String }` and `pub fn apply_recorded(spec: Option<&Spec>, delta: &Delta, provenance: &Provenance) -> Result<(Spec, Vec<Requirement>), DeltaConflict>`. The Vec holds the pre-change requirements, for previous.md. The existing `apply` stays for validation, unchanged in behaviour.

DON'T TOUCH (other open plans own them): mnemo2/src/components/MemoryView.svelte and mnemo2/src/lib/memoryView.ts (plans 2f7266a1 and 0a63d58c), src/tool/agent/search*.rs and src/codegraph (plan f62b8b5b), the team tests hub and its topic folder (plan 7aecac3f).

VERIFY:
- cargo build --workspace --all-targets
- cargo test --workspace --no-fail-fast
- cargo clippy --workspace --all-targets
- npm test --workspace mnemo2 and npm run check --workspace mnemo2, when mnemo2/ changes
- `#![deny(warnings)]` applies. Never run `cargo fmt --all`.
- Find code with Mnemo's search / search_read / graph_* tools and history with memory_search, not grep.
