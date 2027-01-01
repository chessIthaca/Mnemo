# project-lifecycle: text before plan 53f12c4f

### Requirement: A new project is scaffolded write-if-missing
Creating or initialising a project SHALL create its `.coding/` side-car, write an `agent.md` template only when none exists, seed each shipped skill only when its file is missing, and merge the managed `.gitignore` and `.gitattributes` entries into whatever the user already has — appending only the entries not covered, never reordering, rewriting or removing an existing line, and writing nothing at all when the files are already complete.

**Why:** A new project has to be usable by the agent on its first turn, which means a constitution, the shipped skills and the git hygiene that keeps multi-MB caches out of the first commit. Seeding is write-if-missing because the same code path runs on every open of an existing project: re-writing a file the user edited would silently discard their constitution, and rewriting a `.gitignore` they tuned would be worse. Merging only the missing entries with no write when everything is covered is what makes re-initialisation safe to run at any time — which is also how a project whose skill files were deleted gets its baseline back.

**Decisions:**
- Shipped skills are seeded write-if-missing from a compiled-in catalog, not copied from the app's source tree (SPEC b921769a, SPEC b26c2de5).
- `.gitignore`/`.gitattributes` entries are appended under a header when missing and covered-entry detection ignores a leading `/` (git treats `/.coding/memory.db` and `.coding/memory.db` as one pattern).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC b921769a (write-if-missing skills plus merged git-file entries) and SPEC b26c2de5; `src/project/scaffold.rs:103-150` and `src/project/skills_seed.rs`

#### Scenario: A project with a hand-written .gitignore
- **WHEN** a new project is initialised over a folder that already has a `.gitignore` with its own rules
- **THEN** the user's lines stay in place and in order
- **AND** only the missing managed entries are appended

#### Scenario: Re-initialising a complete project
- **WHEN** initialisation runs on a project whose git files already cover every managed entry
- **THEN** neither file is written
- **AND** the existing `agent.md` and skill files are untouched

## Section: Purpose

Opening, creating and switching projects: the Start screen and picker, the registry in `projects.toml`, scaffolding a new project write-if-missing (`.coding/`, `agent.md`, the shipped skills, the managed `.gitignore`/`.gitattributes` entries), eager store seeding, the one-live-instance claim on a project, the workbench layout a project remembers, and the rule that a checkpoint commit stays on the working branch. `worker-lifecycle` owns the worker pool and its placement; `instance-host` owns the process and the machine-wide sharing; `config-files` owns `projects.toml`'s format and save path; `llm-trace`, `plan-cards`, `code-index` and `memory-store` own the workbench tabs this capability lays out; this capability owns the project's own lifecycle.
