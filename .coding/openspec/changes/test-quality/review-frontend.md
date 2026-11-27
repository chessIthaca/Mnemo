# Review F — mnemo2 frontend (plan 518f76dc, step 7)

Scope: every `*.test.ts` under `mnemo2/src` (138 files; 1,616 `it()`/`test()` declarations — vitest
reports more cases because of the `it.each` tables). No code change: this file is the only change.
Method: read the shared CSVs (`coverage-ts.csv`, `coverage.md`), then every test file — titles and
assertions for all 138, whole bodies for the ones named below — and prove strength by deliberate
breaks in `mnemo2/src` (section 6). Targeted runs only: `cd mnemo2; npx vitest run <files>`.

## 1. Coverage of the area

From `coverage-ts.csv` (measured at `0bb3eaaa`, vitest 5.1.1 + `@vitest/coverage-v8`, the step-1 command):

| module group | files | lines | covered | line % | region % |
|---|---|---|---|---|---|
| `mnemo2/src/components/` | 80 | 7,338 | 6,349 | **86.50** | **83.50** |
| `mnemo2/src/lib/` incl. `store/` | 89 | 4,953 | 4,461 | **90.10** | **87.40** |
| `mnemo2/src/lib/store/` | 15 | 1,119 | 942 | **84.20** | **78.60** |
| `mnemo2/src/lib/` without `store/` | 74 | 3,834 | 3,519 | **91.80** | — |
| whole area | — | 12,317 | 10,836 | **87.98** | **84.72** |

Core-logic files under 60% line coverage, with the uncovered behaviour that matters:

| file | line % | regions | uncovered lines | what is uncovered |
|---|---|---|---|---|
| `lib/runtime.ts` | 20.0 | 16.7 | 4 | `probeMnemo2Host` — the whole body (line 26). 24 test files `vi.mock("…/runtime")` it away; no test calls it. |
| `lib/claudeCode.ts` | 33.3 | 28.6 | 4 | `createClaudeCodeTransport`'s `status()`/`connect()` invokes; the tests cover `manualCommands`/`canConnect` only, the page tests mock the transport. |
| `lib/projectEngine.ts` | 45.5 | 50.0 | 6 | the mutating bindings (`add`, `create`, `pickFolder`, attach/cleanup) — only `list`/`preferences` are exercised. |
| `components/TraceResponse.svelte` | 48.1 | 44.1 | 14 | the collapsed-payload and non-JSON branches. |
| `lib/browserEngine.ts` | 50.0 | 47.6 | 9 | half of `createTauriBrowserTransport`'s commands (`history`, `reload`, `setRect`, `setVisible`, `overlay`, `close`, `openExternal`). |
| `components/SpecsPage.svelte` | 51.6 | 45.2 | **165** | the whole page: fork/activate schema, artifact editing, validate, template edit. No test mounts it. |
| `lib/teamEngine.ts` | 56.7 | 58.1 | 13 | transport operations outside `team_dispatch`, `sendWorkerMessage` and the Phase-3 map. |
| `components/PlansView.svelte` | 57.1 | 60.6 | 21 | the plans list/selection states (only reached through `App.navigation.test.ts`). |

Just above the line, still core: `McpPage.svelte` 60.8% (78 uncovered), `lib/diffLines.ts` 65.0% (21 —
`parseUnifiedDiff` edge cases and the `LCS_CELL_BUDGET`/`LCS_FALLBACK_MAX_LINES` fallback),
`TraceContext.svelte` 65.7% (23), `FindingsPanel.svelte` 65.8% (26), `lib/instances.ts` 66.7% (2),
`lib/workerHosts.ts` 68.0% (8), `SafetyPage.svelte` 69.1% (50).

Six components have no test file of their own and no direct importer in any test:
`SpecsPage`, `McpPage`, `FindingsPanel`, `TraceResponse`, `TraceContext`, `PlansView` — they are only
reached as children of `SettingsDialog`, `WorkerDetail`, `TraceDetail` and `App`.
`lib/diffLines.ts` has no importer in any test either; it is covered only through `toolDiff.ts`.

## 2. Bad tests, ranked by harm

Every entry was read in full; each fix keeps the test's real intent.

1. **`lib/store.exports.test.ts:15` "exposes exactly the public exports" and `:44` "the actions object
   keeps its keys".** Criterion: pins a data value (24 store names + the action key list) that no
   behaviour depends on — the module's own comment says it exists to keep the facade stable "after every
   step of the split", and that split is finished (`lib/store/*.ts` exists). Proven behaviour-blind in
   section 6, break 5. Fix: delete both. If a facade guard is wanted, assert three load-bearing members
   (`app` is a store, `actions.openProject` / `actions.sendLeadMessage` are functions).
2. **`components/WorkerRow.test.ts:124` "puts every row's status in one fixed-width column"** (13
   assertions, `flexBasis: "152px"`). Criterion: pins CSS values; proven — `flex: 0 0 152px` →
   `0 0 140px` fails this test alone (break 4) with no behaviour change. Fix: assert the invariant
   (`flexGrow: "0"`, `flexShrink: "0"`, `minWidth: "0"`, overflow hidden on the pill, and that all rows
   share one basis) instead of the literal.
3. **`components/WorkerRow.test.ts:41` "uses small muted task text and a visible progress track"**
   (font size, colour tokens, `height: 2px`, `marginTop: 7px`). Criterion: same pin, 10 assertions of
   trivia. Fix: keep the 3-line clamp and the progress track's presence; drop the pixel and colour
   literals (a redesign must not fail the suite).
4. **`components/WorkerRow.test.ts:156` "truncates a long live label in the column and never the timer"
   and `:192` "leaves the shared status row untruncated where it is not a fixed column"** (8 and 3
   style assertions). Criterion: duplicates of 2/3 split across two tests. Fix: fold into the one
   fixed-column test from 2 as its truncation half.
5. **`components/ModelsPage.test.ts:140` "shows only what Mnemo2 uses and that the per-task model slots
   are not used".** Criterion: snapshot-like pin of copy — asserts the note verbatim
   (`/The per-task model slots in config\.toml \(planning, executing, bug fixing, reviewing\) are not
   used by Mnemo2\./`) and mixes 6 unrelated assertions (section regions, two absence sets). Fix: assert
   the four per-task inputs are absent (the behaviour) and one key phrase (`/per-task model slots/`).
6. **`components/ModelsPage.test.ts:129` "renders the compaction model, vision, code-indexing list and
   budget from the snapshot".** Criterion: static-label-only assertions (`Installed`, `Keyword only`,
   `Status: Not installed`) plus 7 assertions over six unrelated widgets. The status strings come from
   the template, not the snapshot, so they cannot fail on a data change. Fix: assert the snapshot-derived
   values only; assert "Installed" from a second snapshot whose state is installed.
7. **`lib/workerComposer.test.ts`** — seven `closes the box for …` tests (`:11`, `:18`, `:25`, `:32`,
   `:39`, `:97`, `:104`) and two `points at Resume for …` ones (`:46`, `:53`) that repeat one assertion
   with a different status, plus `:60`/`:67`/`:76`/`:82` for the open/steer cases. Criterion: duplicates.
   Fix: one `it.each` table of `status → {open, action, pausable}`; the "keeps the box open" cases
   (`:111`/`:115`/`:119`) become rows of the same table.
8. **`components/BacklogSection.test.ts:255` "explains that the backlog lives in the desktop app outside
   it".** Criterion: static label only — a single presence assertion on an explanatory sentence. Fix:
   assert the behaviour (the tab renders no rows and no write affordance without a transport) or delete.
9. **`components/Toast.test.ts:41` "keeps an error popup past four seconds, then dismisses it at
   twelve".** Criterion: the boundary is not what the name claims — with `ERROR_MS = 8_000` all six
   tests still pass (break 3b); only an 8-second early dismissal is caught. Fix: assert present at
   11,900 ms and gone at 12,100 ms.
10. **`components/Composer.test.ts:821` "never turns a confirmed prompt into an answer to a question that
    arrived meanwhile"** — `await new Promise((resolve) => setTimeout(resolve, 0))` as the sync point.
    Criterion: fixed sleep (flaky under load). Fix: `await vi.waitFor(() => expect(answer).not.toHaveBeenCalled())`.

Considered and **not** findings, so the lead does not re-litigate them: `components/Markdown.test.ts:121`
(150 ms throttle) and `components/WorkerHostsPage.test.ts:126` (pairing-code countdown) use
`vi.useFakeTimers` and are deterministic; `ContextRing.test.ts:90` and `TopBar.test.ts` assert the
`open` class that *is* the tooltip's state (behaviour, not styling); `lib/markdown.test.ts` and
`components/Markdown.test.ts` cover different layers (renderer vs update scheduler) — no duplication.

## 3. Missing behaviour tests

Names are proposals; each states what it must prove.

**Engines / store (core logic).**
- `lib/runtime.test.ts` — `probeMnemo2Host answers only when the Mnemo2 host replies pong`: invokes
  `mnemo2_ping` and returns true on `pong`; `probeMnemo2Host stays false outside Tauri`: returns false
  without invoking; `probeMnemo2Host treats a refused or throwing invoke as not Mnemo2`: false, no
  throw. Closes the only 20% file in the area and the browser-only-mode gate.
- `lib/diffLines.test.ts` — `computeDiff falls back to a whole replace past the LCS cell budget` (set
  both texts so `LCS_CELL_BUDGET` is exceeded; prove the fallback is a full replacement, not a wrong
  LCS), `computeDiff gives up on very large inputs at LCS_FALLBACK_MAX_LINES`, `parseUnifiedDiff reads
  the no-newline marker without dropping the last line`, `parseUnifiedDiff ignores a binary diff header`.
- `lib/browserEngine.test.ts` — `each browser command invokes its own command with its arguments`
  (table over the 12 methods, including `setVisible`'s `seq ?? null`), `an invoke rejection reaches the
  caller unchanged`, `onEvent and onOpenRequest listen on their channels`.
- `lib/claudeCode.test.ts` — `createClaudeCodeTransport invokes claude_code_status and
  claude_code_connect`, `createClaudeCodeTransport is null in a plain browser`.
- `lib/teamEngine.test.ts` — `every transport method sends its own command name` (table over the
  interface, so a new method cannot ship without a case).
- `lib/projectEngine.test.ts` — `create makes the folder and returns the record`, `add rejects a
  duplicate path`, `attach reports a conflicting instance`, `cleanup reports removed and skipped`.
- `lib/workerHosts.test.ts` — the age branches the label formatter still misses (days/weeks) and a
  negative clock skew (last seen in the future must not print a negative age).
- `store/lead.ts`, `store/teamActions.ts`, `store/workbench.ts`, `store/browser.ts`, `store/project.ts`
  are 75–81%: `a failed lead send keeps the draft and surfaces the error`, `a review fix re-runs the
  checks and records the new tip`, `a browser command failure leaves the pane addressable`,
  `openProject restores the last workbench tab`. (Extend the existing `store.*.test.ts` files.)

**Pages (no test file today).**
- `components/SpecsPage.test.ts` — `forking the schema writes a new capability set and selects it`,
  `activating a schema asks once and reports the new active name`, `saving an artifact shows the
  validation error inline instead of dropping the edit`, `the capability list filters as the search box
  is typed`. Largest gap in the area (165 uncovered lines).
- `components/McpPage.test.ts` — `adding a server with a duplicate name is refused inline`,
  `removing a server asks once, then removes it`, `a transport failure leaves the list unchanged and
  shows the error`.
- `components/FindingsPanel.test.ts` — `a finding with no file opens its review evidence`,
  `findings sort by severity, not insertion order`.
- `components/TraceResponse.test.ts` — `a huge tool payload collapses behind its toggle and expands on
  click`, `a response that is not JSON renders as raw text`, `an evicted payload says so`.
- `components/PlansView.test.ts` — `the plans list groups by status and opens the selected plan`,
  `an empty plan list explains how to start one`.
- `components/SafetyPage.test.ts` (extend 4 → ~8) — `a refused shell command shows its reason and the
  allow-list entry that fixes it`, `a save failure keeps the edited list so the user can retry`.

## 4. Protected tests found in the area

Protected names mapped to the frontend (`grep` over `.coding/plans/*.md`): `buildPathChips`,
`webFetchLabel`, `explorerCopiedPngRendersThumbnailBeforeSending`, `panel_widths_are_saved_as_whole_pixels`.

- `dedupePaths` / `buildPathChips` — `lib/toolCardPaths.test.ts:322` and its cases; cites backlog
  `2a03710d`. **Strong**: one chip per file across grouped calls, separator/case normalisation, distinct
  same-basename files. Keep as is.
- `webFetchLabel` — `lib/toolCardPaths.test.ts:755`; cites backlog `69cf7e9c` and a user report.
  **One weak spot**: `:767` "truncates a long url with an ellipsis" pins `url.slice(0, 60)` exactly, so
  a width change fails for no behavioural reason. Strengthen without losing the guard: assert
  `label.length <= 61` and `label.endsWith("…")`, keeping the "header must not stretch" intent.
- `explorerCopiedPngRendersThumbnailBeforeSending` — `components/Composer.test.ts:496`. **Strong**: real
  clipboard `File`, real `attachImages` converter (`vi.importActual`), a genuine 68-byte PNG. Keep.
- `panel_widths_are_saved_as_whole_pixels` → `lib/store.workbenchWidth.test.ts:140` "stores the dragged
  wide width as whole pixels inside the panel bounds". **Strong**: rounding, clamping to the panel bound
  and the null case in one test. Keep.
- `test/tempDir.test.ts` "keeps os.tmpdir() inside the repo target/tmp" (plan `35105099`). A harness
  test, justified; it already asserts containment *and* equality, so it fails for both the wrong drive
  and the wrong folder. Keep — do not "clean it up" as a test-helper test.

## 5. Proposed fix steps (disjoint file ownership)

| step | size | owns (test files only) | work | expected coverage change |
|---|---|---|---|---|
| F1 Delete and shrink the pins | routine | `lib/store.exports.test.ts` (delete), `components/WorkerRow.test.ts`, `components/ModelsPage.test.ts`, `components/BacklogSection.test.ts` | section 2 items 1–6, 8 | no loss (removed assertions are static/pinned); −2 test files, −~15 tests |
| F2 Table-ify the duplicate matrices | trivial | `lib/workerComposer.test.ts`, `lib/workerHosts.test.ts` | item 7 | no loss; the duplicate cases collapse into 2 `it.each` tables |
| F3 Boundary and determinism | routine | `components/Toast.test.ts`, `components/Composer.test.ts` | items 9–10 | none (proves the 12 s boundary it names) |
| F4 Core-logic gaps | medium | new/extended `lib/runtime.test.ts`, `lib/diffLines.test.ts`, `lib/browserEngine.test.ts`, `lib/claudeCode.test.ts`, `lib/teamEngine.test.ts`, `lib/projectEngine.test.ts`, `lib/workerHosts.test.ts` | section 3 engines | runtime 20→100, diffLines 65→~90, browserEngine 50→~95, claudeCode 33→100, teamEngine 57→~85, projectEngine 45→~80, workerHosts 68→~95; lib 90.1→~92 |
| F5 Page gaps | high | new `components/SpecsPage.test.ts`, `components/McpPage.test.ts`, `components/FindingsPanel.test.ts`, `components/TraceResponse.test.ts`, `components/PlansView.test.ts`; extend `components/SafetyPage.test.ts` | section 3 pages | SpecsPage 51.6→~75, McpPage 60.8→~80, FindingsPanel 65.8→~85, TraceResponse 48→~80, PlansView 57→~80, SafetyPage 69→~85; components 86.5→~89 |
| F6 Store gaps | routine | existing `lib/store.test.ts`, `lib/store.teamSync.test.ts`, `lib/store.host.test.ts`, `lib/store.board.test.ts`, `lib/store.workbenchWidth.test.ts` (the store modules are internal: these are the files that already drive each slice) | section 3 store | workbench 75.8, browser 75.9, teamActions 78.1, lead 78.8, project 80.6 → ~88 each; store 84.2→~87 |

F1–F6 touch no file twice; none touches `mnemo2/src/lib/toolCardPaths.test.ts`, `test/tempDir.test.ts`
or any protected test. No step changes product code.

## 6. Proof of strength

Each row: one-line break in `mnemo2/src`, one targeted run, break reverted immediately.
Run for rows 1–4 (one invocation, `npx vitest run src/components/WorkerRow.test.ts
src/lib/workerActivity.test.ts src/components/Markdown.test.ts src/components/Toast.test.ts`):
**6 failed | 54 passed (60)**; each failure attributes to its own break.

| # | break | run | result |
|---|---|---|---|
| 1 | `lib/workerActivity.ts:86` `toolArgs: `${acc}${fragment}`` → `toolArgs: fragment` | `workerActivity.test.ts` | **2 failed** of 23: "builds a shell call's phrase from its streamed argument fragments", "builds a Bash call's phrase from the same fragment stream" — both strong, they pin the accumulation, not the last fragment |
| 2 | `components/Markdown.svelte:18` `STREAM_RENDER_MS 150` → `0` | `Markdown.test.ts` | **2 failed** of 10: "re-renders appended text at most every 150 ms", "drops a pending render on unmount" — strong and deterministic (fake timers) |
| 3a | `components/Toast.svelte:8` `ERROR_MS 12_000` → `4_000` (errors as short-lived as infos) | `Toast.test.ts` | **1 failed** of 6: "keeps an error popup past four seconds, then dismisses it at twelve" |
| 3b | `ERROR_MS 12_000` → `8_000` (dismissed 4 s early) | `Toast.test.ts` | **0 failed** of 6 — the test's boundary is loose (finding 9) |
| 4 | `components/WorkerRow.svelte:88` `.worker-meta flex: 0 0 152px` → `0 0 140px` | `WorkerRow.test.ts` | **1 failed** of 21: "puts every row's status in one fixed-width column" only — a pure CSS value change fails the suite (finding 2) |
| 5 | `lib/store/lead.ts:288` `setLeadDraftText` returns early (real behaviour gone) | `npx vitest run src/lib/store.exports.test.ts src/components/Composer.test.ts src/App.navigation.test.ts` | **30 failed of 40** in Composer, **1 of 15** in App.navigation, **0 of 2 in `store.exports.test.ts`** — the export pin cannot see behaviour (finding 1) |

All six breaks reverted; `git status --porcelain` is empty between runs and before this file was written.

Strong tests proven by the breaks: `workerActivity` shell-phrase, `workerActivity` Bash-phrase,
`Markdown` 150 ms throttle, `Markdown` unmount cancel, `Toast` error-vs-info lifetime (proven for the
lifetime *order*, not for 12 s), `store.startup` "project_open_waits_for_lead_before_dependent_ipc"
(read: a gated transport asserts the real ordering), `store.diff` "ignores an older response after the selected
worker changes" (read: a real stale-response race), `lib/store.workbenchWidth.test.ts:140` (rounding +
clamping in one test).
