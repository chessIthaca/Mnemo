## ADDED Requirements

### Requirement: Mnemo's per-machine files stay out of the user's commits
Each time Mnemo2 opens a project that is a Git checkout, it SHALL make Git ignore every per-machine file Mnemo writes under `.coding/`, including the scratch folder `.coding/tmp/` and the browser folder `.coding/browser/`, by adding the missing managed entries to the repository's local exclude file. This step SHALL write to no other file, SHALL keep every line the exclude file already has, and SHALL NOT hide the files meant to be committed, such as plans, reviews and knowledge. Initialising a project additionally merges the same entries into its `.gitignore`, as the scaffolding requirement says.

**Why:** Task texts and screenshots can quote private code and pages, and a single `git add -A` followed by a push would publish them. Mnemo's own repository ignored the scratch folder, so the gap was invisible here and only existed in users' projects. Relying on each user to add the lines was rejected because nobody knows the folders exist, and editing the tracked `.gitignore` on every open was rejected because it would dirty the checkout that merges require clean.

**Decisions:**
- One list, `MANAGED_GITIGNORE_ENTRIES` in `src/project/scaffold.rs`, names these files; the local exclude file on open and the `.gitignore` merge on initialisation both read it.
- Files that are already committed stay tracked; Mnemo never removes them from a repository.
- Superseded during plan 53f12c4f: "Opening a project that is a Git checkout SHALL make Git ignore every per-machine file Mnemo writes under `.coding/`, including the scratch folder `.coding/tmp/`…" — rejected because The first wording said no tracked file is changed, which contradicted the `.gitignore` merge that initialising a project does.

#### Scenario: Task texts and screenshots in a user's project
- **WHEN** Mnemo opens a Git project whose own `.gitignore` names none of Mnemo's folders
- **WHEN** a task text is written under `.coding/tmp/` and a screenshot under `.coding/browser/`
- **THEN** `git status` lists neither of them
- **AND** a new plan file under `.coding/plans/` is still listed

#### Scenario: Opening the project again
- **WHEN** Mnemo opens the same project a second time
- **THEN** the exclude file is unchanged, byte for byte
- **AND** the user's own lines in it are intact

## MODIFIED Requirements

### Requirement: A new project is scaffolded write-if-missing
Creating or initialising a project SHALL create its `.coding/` side-car, write an `agent.md` template only when none exists, seed each shipped skill only when its file is missing, and merge the managed `.gitignore` and `.gitattributes` entries into whatever the user already has — appending only the entries not covered, never reordering, rewriting or removing an existing line, and writing nothing at all when the files are already complete.

**Why:** A new project has to be usable by the agent on its first turn, which means a constitution, the shipped skills and the git hygiene that keeps multi-MB caches out of the first commit. Seeding is write-if-missing because initialisation may run again on a project that already has its files, and the shipped skills are seeded again on every open: re-writing a file the user edited would silently discard their constitution, and rewriting a `.gitignore` they tuned would be worse. Merging only the missing entries with no write when everything is covered is what makes re-initialisation safe to run at any time — which is also how a project whose skill files were deleted gets its baseline back.

**Decisions:**
- Shipped skills are seeded write-if-missing from a compiled-in catalog, not copied from the app's source tree (SPEC b921769a, SPEC b26c2de5).
- `.gitignore`/`.gitattributes` entries are appended under a header when missing and covered-entry detection ignores a leading `/` (git treats `/.coding/memory.db` and `.coding/memory.db` as one pattern).

#### Scenario: A project with a hand-written .gitignore
- **WHEN** a new project is initialised over a folder that already has a `.gitignore` with its own rules
- **THEN** the user's lines stay in place and in order
- **AND** only the missing managed entries are appended

#### Scenario: Re-initialising a complete project
- **WHEN** initialisation runs on a project whose git files already cover every managed entry
- **THEN** neither file is written
- **AND** the existing `agent.md` and skill files are untouched

