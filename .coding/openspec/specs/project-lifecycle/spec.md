# Project lifecycle

## Purpose
Opening, creating and switching projects: the Start screen and picker, the registry in `projects.toml`, scaffolding a new project write-if-missing (`.coding/`, `agent.md`, the shipped skills, the managed `.gitignore`/`.gitattributes` entries), keeping Mnemo's per-machine files out of Git through the repository's local exclude file each time a project opens, eager store seeding, the one-live-instance claim on a project, the workbench layout a project remembers, and the rule that a checkpoint commit stays on the working branch. `worker-lifecycle` owns the worker pool and its placement; `instance-host` owns the process and the machine-wide sharing; `config-files` owns `projects.toml`'s format and save path; `llm-trace`, `plan-cards`, `code-index` and `memory-store` own the workbench tabs this capability lays out; this capability owns the project's own lifecycle.

## Requirements

### Requirement: Opening a project lands in its agent UI
Opening a project that exists SHALL attach it to this window, start or resume its lead, and land the user in the agent UI — the project page and the workbench — and SHALL NOT show a switch or confirmation dialog because the target lacks `.coding/`. Opening it SHALL create the missing `.coding/` before the lead starts.

**Why:** The project is the unit of work, so "open" has to mean the workbench for that project, not a prompt about it; two bugs (d7fdeba3, 3df28373) were exactly this, with the switch dialog standing in for the project because the open path treated a missing `.coding/` as a failure instead of something to create. Creating the side-car on open is what makes every later feature — memory, plans, backlog, specs — available without a separate "init" step the user would have to know about.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · BUG d7fdeba3 "Fix open-existing-project landing on switch dialog instead of Mnemo UI" and BUG 3df28373; `src/app/project.rs:150-190`

#### Scenario: Opening an existing project
- **WHEN** the user picks a project that already has `.coding/`
- **THEN** the window shows that project's agent UI
- **AND** no switch dialog appears

#### Scenario: A folder that was never a Mnemo project
- **WHEN** the user opens a folder with no `.coding/`
- **THEN** `.coding/` is created and seeded
- **AND** the window lands in that project's agent UI

### Requirement: A new project is scaffolded write-if-missing
Creating or initialising a project SHALL create its `.coding/` side-car, write an `agent.md` template only when none exists, seed each shipped skill only when its file is missing, and merge the managed `.gitignore` and `.gitattributes` entries into whatever the user already has — appending only the entries not covered, never reordering, rewriting or removing an existing line, and writing nothing at all when the files are already complete.

**Why:** A new project has to be usable by the agent on its first turn, which means a constitution, the shipped skills and the git hygiene that keeps multi-MB caches out of the first commit. Seeding is write-if-missing because initialisation may run again on a project that already has its files, and the shipped skills are seeded again on every open: re-writing a file the user edited would silently discard their constitution, and rewriting a `.gitignore` they tuned would be worse. Merging only the missing entries with no write when everything is covered is what makes re-initialisation safe to run at any time — which is also how a project whose skill files were deleted gets its baseline back.

**Decisions:**
- Shipped skills are seeded write-if-missing from a compiled-in catalog, not copied from the app's source tree (SPEC b921769a, SPEC b26c2de5).
- `.gitignore`/`.gitattributes` entries are appended under a header when missing and covered-entry detection ignores a leading `/` (git treats `/.coding/memory.db` and `.coding/memory.db` as one pattern).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC b921769a (write-if-missing skills plus merged git-file entries) and SPEC b26c2de5; `src/project/scaffold.rs:103-150` and `src/project/skills_seed.rs`
- 2027-01-01 · modified · plan 53f12c4f "Git ignores Mnemo's task texts and web page screenshots in every project" · the why separates what initialisation writes from what every open writes · [change](../../changes/archive/2027-01-01-53f12c4f-git-ignores-mnemo-s-task-texts-and-web-pa/)

#### Scenario: A project with a hand-written .gitignore
- **WHEN** a new project is initialised over a folder that already has a `.gitignore` with its own rules
- **THEN** the user's lines stay in place and in order
- **AND** only the missing managed entries are appended

#### Scenario: Re-initialising a complete project
- **WHEN** initialisation runs on a project whose git files already cover every managed entry
- **THEN** neither file is written
- **AND** the existing `agent.md` and skill files are untouched

### Requirement: A new project's stores are seeded eagerly
Creating a new project SHALL create its `.coding/memory.db` with the schema applied and index its code into `.coding/codegraph.db` before the first session, forwarding index progress while it runs. Re-seeding an already-initialised project SHALL be a no-op on an existing memory database.

**Why:** The first session after switching is the moment the user judges the product, and a store created on first use makes that session start with empty semantic and source search — the symptom PLAN 30f91ae9 was written for. Seeding at creation moves the cost to the moment the user is already waiting for a new project to appear, and the progress forwarding keeps a large first index from looking like a hang. Idempotence matters because creation and open share the seeding path.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · PLAN 30f91ae9 "New-project eager store seeding"; `Project::seed_stores` in `src/app/project.rs:202-250`

#### Scenario: Creating a project
- **WHEN** the user creates a project from the Start screen
- **THEN** `memory.db` exists with its schema before the first session
- **AND** the code index is built while creation runs

#### Scenario: Seeding twice
- **WHEN** seeding runs on a project whose memory database already exists
- **THEN** the existing database is reused
- **AND** nothing in it is reset

### Requirement: A project that is gone or already open is reported
The project list SHALL report a registered project whose folder is missing, or was not created by Mnemo2, as unavailable with the reason, and SHALL keep listing the others. Attaching a project that another live instance holds SHALL report the conflict with that instance's process id, and SHALL proceed only when the user explicitly overrides it. No command SHALL silently open a different project than the one named.

**Why:** The registry is shared by every window and every instance, so a list that hid a broken entry would leave the user with a project they can see in no UI and cannot remove. Reporting the reason next to the entry is what makes it fixable. The attach conflict is the same principle for a live claim: two windows driving one project would both write its plan board and backlog, so the second one is told who holds it and can only proceed on purpose.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `ProjectRecord.available`/`state_error` and the attach claim in `src-tauri/src/mnemo2/project.rs:50-54,217-232,627-690`

#### Scenario: A project folder was deleted
- **WHEN** the Start screen lists a project whose folder no longer exists
- **THEN** the entry is shown as unavailable with the reason
- **AND** the other projects still list

#### Scenario: Two windows, one project
- **WHEN** a second instance attaches a project a live instance already holds
- **THEN** it reports the conflict and the holder's process id
- **AND** it does not open the project unless the user overrides

### Requirement: The project and the workbench layout survive a restart
Mnemo2 SHALL remember, per project, which workbench tabs were open, the selected tab, the workbench width and the board column width, and SHALL restore them the next time that project is opened or the app restarts. A width outside the accepted range SHALL be refused rather than stored, a missing width (saved before the column existed) SHALL fall back to the default, and pending layout changes SHALL be flushed when the project is closed or switched away.

**Why:** The workbench is where a person spends the session — the plan tab, the diff, the trace — and having to reopen and resize it after every restart is a cost paid per switch. Storing it per project rather than globally is what makes two projects each keep their own working shape. Validating the range on save keeps a corrupt or truncated value from opening a project into an unusable layout, and the flush exists because a debounced save that is never flushed would lose the last change of the session.

**Decisions:**
- The preferences are per project in the project registry, and the board width is bounded (300 to 8192 pixels) at the save path, not only in the UI.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · PLAN 96d00b94 (freely resizable lead panel) and BUG 303c24d3/3df28373 on the switch path; `ProjectPreferences` in `src-tauri/src/mnemo2/project.rs:115-190` and `mnemo2/src/lib/store/preferences.ts`

#### Scenario: Restarting the app
- **WHEN** the app restarts on a project whose workbench was open on the Diff tab
- **THEN** the workbench reopens on the Diff tab
- **AND** the widths are the ones the user dragged

#### Scenario: Switching away with a pending save
- **WHEN** the user resizes the board column and immediately switches project
- **THEN** the pending layout change is flushed for the project being left

#### Scenario: A corrupt width
- **WHEN** a stored board width is outside the accepted range
- **THEN** the save is refused naming the range
- **AND** the stored width is not replaced with the bad value

### Requirement: A checkpoint commit never lands on main
A checkpoint commit — the bookkeeping commit that records `.coding/` state before work begins — SHALL land on the project's working branch, and SHALL NOT be committed on `main` or `master`: when the session sits on `main`, the checkpoint SHALL first fork or resume the per-directory working branch and commit there, and when no branch can be prepared it SHALL refuse and commit nothing.

**Why:** The constitution forbids committing to `main`, and a checkpoint is a real commit that a later step builds on; the bug this rule answers (BUG ad81eb38) was a per-item checkpoint that ran before any branch guard and committed straight onto `main` right after a merge had left the session there. Forking the working branch before the commit fixes it at the only place that can: the checkpoint itself. Refusing when the fork fails is the other half — a checkpoint that gives up and commits "just this once" is how `main` gets dirty, so failing loudly is the safer outcome.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · BUG ad81eb38 "Run-All pre-item checkpoint commits to main — no branch guard before checkpointing"; the surviving guard in `src/project/git_ops.rs:2180-2290` (ungoverned in `config.yaml` for now; batch 3's `merge-gate` decides its owner)

#### Scenario: A checkpoint taken on main
- **WHEN** a checkpoint runs while the session is on `main`
- **THEN** the working branch is forked or resumed
- **AND** the checkpoint commit lands on that branch

#### Scenario: No branch can be prepared
- **WHEN** the working branch cannot be created or checked out
- **THEN** the checkpoint reports the failure
- **AND** nothing is committed and `main` is untouched

### Requirement: Mnemo's per-machine files stay out of the user's commits
Each time Mnemo2 opens a project that is a Git checkout, it SHALL make Git ignore every per-machine file Mnemo writes under `.coding/`, including the scratch folder `.coding/tmp/` and the browser folder `.coding/browser/`, by adding the missing managed entries to the repository's local exclude file. This step SHALL write to no other file, SHALL keep every line the exclude file already has, and SHALL NOT hide the files meant to be committed, such as plans, reviews and knowledge. Initialising a project additionally merges the same entries into its `.gitignore`, as the scaffolding requirement says.

**Why:** Task texts and screenshots can quote private code and pages, and a single `git add -A` followed by a push would publish them. Mnemo's own repository ignored the scratch folder, so the gap was invisible here and only existed in users' projects. Relying on each user to add the lines was rejected because nobody knows the folders exist, and editing the tracked `.gitignore` on every open was rejected because it would dirty the checkout that merges require clean.

**Decisions:**
- One list, `MANAGED_GITIGNORE_ENTRIES` in `src/project/scaffold.rs`, names these files; the local exclude file on open and the `.gitignore` merge on initialisation both read it.
- Files that are already committed stay tracked; Mnemo never removes them from a repository.
- Superseded during plan 53f12c4f: "Opening a project that is a Git checkout SHALL make Git ignore every per-machine file Mnemo writes under `.coding/`, including the scratch folder `.coding/tmp/`…" — rejected because The first wording said no tracked file is changed, which contradicted the `.gitignore` merge that initialising a project does.

**History:**
- 2027-01-01 · added · plan 53f12c4f "Git ignores Mnemo's task texts and web page screenshots in every project" · scratch and browser folders joined the managed ignore list (revised during plan) · [change](../../changes/archive/2027-01-01-53f12c4f-git-ignores-mnemo-s-task-texts-and-web-pa/)

#### Scenario: Task texts and screenshots in a user's project
- **WHEN** Mnemo opens a Git project whose own `.gitignore` names none of Mnemo's folders
- **WHEN** a task text is written under `.coding/tmp/` and a screenshot under `.coding/browser/`
- **THEN** `git status` lists neither of them
- **AND** a new plan file under `.coding/plans/` is still listed

#### Scenario: Opening the project again
- **WHEN** Mnemo opens the same project a second time
- **THEN** the exclude file is unchanged, byte for byte
- **AND** the user's own lines in it are intact

## History

- 2027-01-01 · plan 53f12c4f "Git ignores Mnemo's task texts and web page screenshots in every project" · added "Mnemo's per-machine files stay out of the user's commits" — scratch and browser folders joined the managed ignore list (revised during plan); modified "A new project is scaffolded write-if-missing" — the why separates what initialisation writes from what every open writes; Purpose: the purpose names the exclude entries written each time a project opens · [change](../../changes/archive/2027-01-01-53f12c4f-git-ignores-mnemo-s-task-texts-and-web-pa/)
