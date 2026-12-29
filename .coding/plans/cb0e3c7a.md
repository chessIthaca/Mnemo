# Plan: tree-sitter-c-sharp 0.25: index C# code in every #if branch

## Goal
Mnemo uses tree-sitter-c-sharp 0.25.0, and the code graph still finds every C# symbol and call it found with 0.24, including code in `#elif` and `#else` branches.

## Kind
implementation

## Context
**Why.** Dependabot PR #202 (0.24.0 -> 0.25.0) was left out of v2.15.0 because a grammar bump can change what the code graph sees. Its CI is green, but the bump alone loses code.

**What 0.25 changes (measured by the lead, both grammars on tree-sitter 0.27.3, ABI 15 in both).**
- 0.24 parsed `#if` / `#elif` / `#else` as nested nodes, so declarations in every branch were in the tree. 0.25 parses only the first branch and returns everything from `#elif` or `#else` up to `#endif` as one opaque `preproc_else` token. `visit_csharp` never sees that code, so its symbols and calls vanish without an error.
- `union Shape(Circle, Square) { ... }` is now a `union_declaration` node (fields `name`, `cases`, `body`). 0.24 gave an ERROR node.
- The callee of `obj?.Maybe()` is now a `member_binding_expression` (field `name`). In 0.24 it was a `conditional_access_expression`.
- Every other node kind and field that `visit_csharp` in `src/codegraph/extract.rs` reads is unchanged.

**The fix.** Blank the conditional directive lines with spaces before parsing, so every branch parses as ordinary sibling code. Byte offsets, rows and columns stay the same, so symbols keep their true lines and node text can still be read from the original source.

**Evidence.** 1,754 files of Newtonsoft.Json and Polly (422 with `#else`/`#elif`), compared with 0.24:

| Parse | Definitions lost | Definitions gained | Calls lost | Files with parse errors |
|---|---|---|---|---|
| 0.24 (today) | - | - | - | 57 |
| 0.25 as it is | 11 | 38 | 583 | 0 |
| 0.25 with directives blanked | 2 | 40 | 305 | 4 |

The 2 definitions still lost are classes 0.24 wrongly named `HAVE_ASYNC_DISPOSABLE`. The remaining lost calls sampled come from files 0.24 could not parse cleanly, where it produced garbage names.

**Rejected.**
- Walking the text of each `preproc_else` token as its own snippet: a method outside its class body parses as a local function, and nested blocks need recursion.
- Parsing twice (raw and blanked) and merging: on the corpus it found nothing the blanked parse alone did not find.
- Staying on 0.24: 57 corpus files have parse errors there, against 4.

**Update rule.** Never merge Dependabot's branch. Cargo.lock may change only in the tree-sitter-c-sharp entry and must keep no `[[patch.unused]]`.

**Verification.** `cargo test -p mnemo --lib codegraph`, `cargo test --test integration cargo_lock_keeps`, then the `.coding/checks.toml` worker commands.

## Acceptance scenarios
- Indexing a C# file whose classes sit in `#if`, `#elif` and `#else` branches finds all of them, each at its true line.
- `git diff` of Cargo.lock shows only the tree-sitter-c-sharp version and checksum.
- A project indexed before the update re-parses each file once and then skips unchanged files again.

## Spec changes

### code-index

#### ADDED Requirements

##### Requirement: C# code in every conditional branch is indexed
The code index SHALL extract the symbols and calls of C# code in every branch of a conditional directive (`#if`, `#elif`, `#else`), each at its true line in the file, whichever branch a compiler would pick. Source positions SHALL be those of the original file.

**Why:** The index answers questions about the source, not about one build configuration, and a project often keeps one platform's code in an #else branch. The tree-sitter-c-sharp 0.25 grammar returns every branch after the first as one opaque token, so that code would vanish from the index without an error. Staying on the older grammar was rejected because it fails to parse far more real files; parsing each branch as its own snippet was rejected because a method outside its class parses as something else.

**Decisions:**
- Conditional directive lines are blanked with spaces before parsing, so all branches parse as sibling code and every offset stays the same.
- The extractor version was raised, so existing indexes re-parse each file once by themselves.

###### Scenario: Classes in different branches
- **WHEN** a C# file declares one class under `#if`, one under `#elif` and one under `#else`
- **THEN** the index holds all three classes, each at its own line

###### Scenario: Methods in an #else branch of a class
- **WHEN** a class body has one method under `#if` and another under `#else`, and the second calls a function
- **THEN** both are indexed as methods of that class
- **AND** the call is recorded from the second method

### code-index

#### MODIFIED Requirements

##### Requirement: The graph survives a restart and re-derives on drift
The code graph SHALL persist in `<root>/.coding/codegraph.db` and SHALL survive a restart without a full re-parse. The one exception is an update that changes what the extractor records: the next pass SHALL then re-parse each file once and skip unchanged files again afterwards. Each pass SHALL prune the rows of deleted files, replace one changed file's symbols and refs in a single transaction, and re-resolve call and import edges from the stored refs so a symbol that moved is re-pointed without re-parsing unchanged files. The OS watcher SHALL trigger one debounced incremental pass for every create, modify and remove event it receives, and a new file SHALL trigger that pass even where the watch receives no create notifications, through the modify event its write produces. A watcher or pass failure SHALL be logged and skipped rather than fatal; an inline index repair SHALL record one structured staleness line per stale file instead of only a count.

**Why:** A graph that is thrown away on every start makes the first symbol question of every session slow, and the cross-file edges are derived data that can be recomputed from stored refs far more cheaply than by parsing the tree again. Rows written by an older extractor would stay wrong for every file nobody edits, so each file carries the extractor version that wrote it and is re-parsed once when that version is older; asking the user to rebuild the index by hand was rejected. A debounced watcher keeps a working tree's graph current while the user types, but it must never be able to break the session, so its failures are diagnostics. The staleness log exists because a bare reindexed-N-stale-files count cannot answer why files went stale; the log is what makes a recurring drift diagnosable.

**Decisions:**
- Ref edges are re-resolved after a changed file's rows are replaced, so an unchanged file's call to a moved symbol follows it (src/codegraph/store.rs:5-20).
- Staleness is logged as one line per file with its cause class, and the log is append-only, size-capped and rotated; a failed write is reported on stderr and swallowed (src/index_staleness.rs:5-28).
- Each file's rows carry the extractor version that wrote them; an older version counts as stale in the next pass.

###### Scenario: A restart
- **WHEN** Mnemo2 is restarted on an indexed project
- **THEN** symbol questions are answered from the stored graph without a full re-parse

###### Scenario: An update changes what the extractor records
- **WHEN** a project indexed by an older extractor version is opened
- **THEN** the next pass re-parses each file once
- **AND** the pass after it skips every unchanged file

###### Scenario: A changed file
- **WHEN** one file changes
- **THEN** the pass replaces its symbols and refs in one transaction
- **AND** callers in unchanged files point at the re-derived symbols

###### Scenario: A deleted file
- **WHEN** a file is removed from the tree
- **THEN** the pass prunes its rows

###### Scenario: A new file without create notifications
- **WHEN** a source file is written in a project whose watch receives no create notifications
- **THEN** one incremental pass indexes it

###### Scenario: The watcher fails
- **WHEN** the file watcher or an incremental pass fails
- **THEN** the failure is logged and the session continues

## Steps
- [x] 1. **Bump tree-sitter-c-sharp to 0.25.0 and blank conditional directives before parsing C#** Intent: after this step the code graph runs on the 0.25 grammar and indexes the code of every conditional branch at its true line. Files: `Cargo.toml`, `Cargo.lock`, `src/codegraph/extract.rs`, `src/codegraph/schema.rs`, `CHANGELOG.md`. 1. Dependency. In `Cargo.toml` set `tree-sitter-c-sharp = "0.25.0"`, then run `cargo update -p tree-sitter-c-sharp --precise 0.25.0`. The Cargo.lock diff must be exactly that package's `version` and `checksum` lines. 2. New private function in `src/codegraph/extract.rs`, next to the C# walk: ```rust /// `source` with every C# conditional directive line blanked (doc: why, see below) fn blank_csharp_conditionals(source: &str) -> std::borrow::Cow<'_, str> ``` - A line is a conditional directive when, after leading whitespace (and a leading BOM on the first line), it starts with `#`, then optional spaces or tabs, then exactly one of the words `if`, `elif`, `else`, `endif`. The word ends at the first character that is not an ASCII letter, digit or underscore, so `#iffy` is not a directive. - Every byte of such a line except `\r` and `\n` becomes one ASCII space. A multi-byte character becomes as many spaces as it has bytes. The result has the same byte length, and every other line is unchanged. - `#region`, `#endregion`, `#pragma`, `#define`, `#undef`, `#nullable`, `#line`, `#error` and `#warning` stay as they are. - With no conditional directive it returns `Cow::Borrowed(source)`. - The doc comment says why: the 0.25 grammar returns `#elif`/`#else` branches as one opaque token, so without blanking their symbols are lost. 3. In `extract_file_with`, for `Lang::CSharp` only, parse the blanked text. `Ctx.src` and `Ctx.lines` keep the original `source`. Other languages parse `source` exactly as today. 4. In `visit_csharp`, add `"union_declaration"` to the `struct_declaration` arm (`SymbolKind::Struct`: the compiler lowers a union to a struct). 5. In `callee_call_kind`, add `"member_binding_expression"` to the `RefKind::MethodCall` kinds, and name it next to `member_access_expression` (C#) in the doc comment. 6. In `src/codegraph/schema.rs` raise `EXTRACTOR_VERSION` from 3 to 4 and add the reason to its doc comment in the style of v1 to v3 (v4: C# symbols from every conditional branch, unions, and `a?.B()` as a method call). An existing index then re-parses each file once by itself. 7. In `CHANGELOG.md` under `## [Unreleased]`, add a `### Changed` section with one plain-language bullet: the code graph uses tree-sitter-c-sharp 0.25, which parses more C# files without errors, and it indexes the code in every `#if`, `#elif` and `#else` branch, C# unions, and `a?.B()` calls. Tests, in the existing `tests` module of `src/codegraph/extract.rs`: - `csharp_indexes_every_conditional_branch`: one source with `#if` / `#elif` / `#else` around whole classes in a namespace, an `#if` / `#else` pair around two methods inside a class, one nested `#if`, and a method whose attributes are split by `#if [A] #endif [B]`. Every class and method is found with the right kind (`Method` inside a class) and exact `start_line`. A call inside an `#else` method is a ref from that method. The class contains the methods from both of its branches. - `blanking_csharp_conditionals_keeps_every_offset`: same byte length and the same newline positions, with LF and with CRLF. Covers `# if X`, a directive with a trailing comment containing `ü`, an indented `#endif`, and a BOM before a first-line `#if`. `#region`, `#pragma` and `#iffy` lines are unchanged. A source without conditionals returns `Cow::Borrowed`. - `extracts_csharp_unions_and_conditional_calls`: `public union Shape(Circle, Square) { public int Area() => Calc(); }` gives a `Struct` named `Shape` and a `Method` named `Area`. `obj?.Maybe();` in a method is a `MethodCall` ref named `Maybe` from that method. - `extracts_csharp_symbols_and_calls` stays unchanged and passes. Order: write `csharp_indexes_every_conditional_branch` first. Run it after the bump and before the blanking, and report that it fails there because the `#elif`/`#else` symbols are missing. Then add the blanking and show it passing. Done: - The three new tests and the whole `codegraph` module pass. - `cargo test --test integration cargo_lock_keeps` passes. - All worker commands of `.coding/checks.toml` pass. - One commit on your branch. Don't touch: the fastembed line and lock entries (another plan owns them), every other file of the code graph module, and the frontend.

## Interfaces
- 2026-12-29: `Cargo.toml` and `Cargo.lock` are shared with the fastembed 8 plan, which may run at the same time. This plan changes only the `tree-sitter-c-sharp` requirement line and that package's lock entry.

## Progress
- 2026-12-29 step 1 done: step 1 merged: csharp025w1 (csharp025w1) on deepseek-flash, merge commit acad0ade; review: Step 1 is done as specified at 577b50c0. tree-sitter-c-sharp is 0.25.0 and Cargo.lock changed only in that package's version and checksum, which match Dependabot #202. Conditional directive lines are blanked in the text given to the C# parser only, so symbols in #elif and #else branches stay in the graph at their true lines. Unions are indexed as structs, a?.B() is a method call, and EXTRACTOR_VERSION is 4. No findings.
- 2026-12-29 lead check passed at 43801a37 with 1 merge(s) of this plan in it
- 2026-12-29 closing verification recorded: Built a check program against the merged tree (43801a37, tree-sitter-c-sharp 0.25.0). A C# file with classes under #if, #elif and #else and methods under #if/#else: all three classes and both methods …
