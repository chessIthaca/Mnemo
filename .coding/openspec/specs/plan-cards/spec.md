# Plan cards

## Purpose
The board surface where a person reads plans: the Plans page with its cards beside a resizable backlog column, the card expanded into the plan document it does not already show, step markers that reflect the plan file, the workers stamped on a step, the open/closed scope of the tab, the worker's own Plan tab, and the board that follows the host's change event instead of polling. `plan-board` owns the plan file's format, the plan tools and the spec-impact gate on plan creation; `backlog` owns the ideas column and its content; `project-lifecycle` owns the saved workbench preferences that hold the column widths and the open tab; `worker-lifecycle` owns the workers whose stamps a step shows. This capability owns what a person reads on the board.

## Requirements

### Requirement: A plan card is the plan file, not a summary
The Plans page SHALL render one card per plan in a single column, with the backlog column beside it, and the card SHALL show the plan's title, goal, kind, status, a done/total step count and one line per step — all read from the plan file. The card SHALL NOT paraphrase or invent text the plan file does not carry. A plan id handed to the tab that the board does not list SHALL be reported as not on the board, not rendered as an empty card.

**Why:** A person at the board is deciding what to work on, and the plan file is the authority on what a plan says; a card that restated it would be a second copy that drifts. Collapsing each step to one line keeps the board skimmable while the full text stays one click away. The not-found case matters because the Memory tab hands plan ids over: an id the board has dropped must produce a visible note, or the click looks like a no-op and the reader cannot tell a missing plan from a failed load.

**Decisions:**
- White plan cards on a grey page, with the backlog as a resizable right column (SPEC 39af63f1, PLAN 018f28d3).
- The backlog column's width is a workbench preference saved per project by `project-lifecycle`, not board state.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the card layout and content come from SPEC 39af63f1 and PLAN 018f28d3; the not-found note from `mnemo2/src/components/PlanTab.svelte:189-191`

#### Scenario: Reading the board
- **WHEN** the Plans page opens with three open plans
- **THEN** it shows three cards in one column beside the backlog
- **AND** each card shows the plan's title, goal, kind and a done/total step count
- **AND** each step is one line, ticked when the plan file ticks it

#### Scenario: A handed-over plan the board does not list
- **WHEN** the Memory tab hands over a plan id the board does not carry
- **THEN** the tab says the plan is not on this project's board
- **AND** no empty card is rendered

### Requirement: The expanded card adds what the card leaves out
Opening a card's details SHALL read that plan's document from the host and show the sections the collapsed card does not already show — kind, context, acceptance scenarios, decisions, interfaces and progress — with the Steps section kept only when the card shows bare step headers. A document that cannot be read SHALL show its error rather than an empty document. An expanded card SHALL re-read its document when the board changes while the tab stays open.

**Why:** The card already carries the title, the goal and one line per step, so rendering the whole file again buries the reasoning the card cannot show — the context, the acceptance scenarios and the decisions. Keeping the Steps section only when the steps are bare headers keeps the expansion honest about what the card left out. Re-reading on a board change is what lets an expanded card follow edits the lead makes mid-plan, and an error line distinguishes "the file is not readable" from "the plan says nothing".

**Decisions:**
- The trimming lives in one pure helper (`planDetailMarkdown`), so the card and the document cannot disagree about what is left out.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC d251bcce (a top-level Plans tab whose cards expand to the full plan); the trim rules are documented in `mnemo2/src/lib/planDocument.ts`

#### Scenario: Expanding a card
- **WHEN** the user opens Details on a card whose plan carries Context, Acceptance scenarios and Decisions
- **THEN** the expansion shows those sections
- **AND** it does not repeat the title, the goal or the step lines already on the card

#### Scenario: The document cannot be read
- **WHEN** reading the plan document fails
- **THEN** the expansion shows the error text
- **AND** the card's steps still render from the board snapshot

### Requirement: A complete plan shows no open step
A card for a complete plan SHALL show every step as done, including steps a review fix appended before the plan closed, and SHALL NOT show an open marker on any of them. A step's done state SHALL come from the plan file's checkbox as the board snapshot reports it, and the card SHALL NOT offer a second way to tick a step: the marker is display-only.

**Why:** The defect that produced this rule (BUG 459cf7df) was a Complete plan whose card still showed open steps, because the steps a review fix appended were ticked after the completion frame. A board that says Complete and shows open work at the same time is the exact screen a person uses to decide whether work is finished. Keeping the marker display-only keeps one write path — the plan file, through the plan tools — so the card cannot disagree with the file it renders.

**Decisions:**
- The tick belongs to the plan file and its tools (`plan-board`); the board only displays it.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · BUG 459cf7df "Finish ticks appended review-fix steps — a Complete plan frame shows no open checkbox"

#### Scenario: Complete after a review fix
- **WHEN** a plan is complete and a review fix appended steps before it closed
- **THEN** the card shows those appended steps as done
- **AND** no step on the card shows an open marker

#### Scenario: The marker is not an editor
- **WHEN** the user clicks a step marker
- **THEN** nothing is written to the plan file

### Requirement: A step names the worker stamped on it
A step line SHALL show each worker stamped on it, with that worker's status, when the board snapshot carries a stamp, and SHALL show no chip when it carries none. Selecting a chip SHALL open that worker; the card SHALL NOT infer ownership from the step's text.

**Why:** A plan step and the worker executing it are separate records, and the board is where a person joins them: the step says what will happen, the chip says who is doing it and in what state. Inferring the worker from the step text would guess wrong as soon as a step is re-dispatched or a worker covers several steps, and a guessed chip is worse than none because it looks authoritative. The stamps themselves are `worker-lifecycle`'s records; the card only joins them to the step they name.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the step-worker chips in `mnemo2/src/components/PlanTab.svelte:152-163` and `BoardStepWorker` in `mnemo2/src/lib/boardState.ts`; `worker-lifecycle` owns the stamps

#### Scenario: A stamped step
- **WHEN** a step carries two worker stamps
- **THEN** the step line shows two chips, each naming its worker and status
- **AND** selecting a chip opens that worker

#### Scenario: An unstamped step
- **WHEN** a step carries no worker stamp
- **THEN** the step line shows no chip

### Requirement: The Plan tab lists open plans first, closed plans behind a disclosure
The Plan tab SHALL list open plans first. When the tab's scope is the Plans page it SHALL also offer the closed plans, newest close first, behind a collapsed disclosure; when its scope is the workbench it SHALL list only open plans and link out to the full list. The open step count and the order SHALL be derived from the board snapshot, not stored in the window.

**Why:** The workbench tab is the panel a person keeps open while work happens, so finished work there is noise; the Plans page is the archive, so it must not hide it. PLAN 96d00b94 asked for "only open plans" and this is the settled split: open-only in the workbench, open first and closed collapsed on the page. Deriving both from the snapshot means a plan that closes moves groups without the window keeping a stale copy.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · PLAN 96d00b94; ordering and grouping in `mnemo2/src/lib/boardState.ts:36-55`

#### Scenario: A plan completes while the tab is open
- **WHEN** an open plan closes and the board changes
- **THEN** the plan leaves the open list
- **AND** it appears under the collapsed closed disclosure on the Plans page

#### Scenario: The workbench tab
- **WHEN** the workbench Plan tab renders
- **THEN** only open plans are listed
- **AND** a control leads to the full list of plans

### Requirement: The board follows the host's board event, not a poller
The board SHALL refresh from the host's payload-less board-changed event, and SHALL NOT poll the board on a timer. Without a Tauri host — the component tests and the preview page — the transport SHALL fall back to the planted preview or report that the board needs the desktop app, and SHALL NOT present the fallback as live project data.

**Why:** The board changes on plan creation, step ticks, worker stamps and plan closure, and a poller would either lag those moments or burn cycles chasing them; one event from the host that owns the files is both cheaper and more accurate. The fallback exists so the components can be tested and previewed without a host, but a preview shown as live data would be a lie the reader cannot detect.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `mnemo2/src/lib/boardEngine.ts` (the `mnemo2://board-changed` channel, 3-method transport and preview seed)

#### Scenario: The lead ticks a step
- **WHEN** the host reports that the board changed
- **THEN** the tab re-reads the snapshot
- **AND** no timer is involved

#### Scenario: No desktop host
- **WHEN** the board component runs without a Tauri host
- **THEN** it shows the preview seed or says it needs the desktop app
- **AND** it does not claim live project data

### Requirement: The worker's Plan tab shows the plan and the specs it changes
A worker's Plan tab SHALL show the whole plan that worker runs — goal, spec changes, acceptance scenarios and steps — with the worker's own step named in the tab header, and, below it, the current spec of every capability the plan's spec changes touch, read when its fold opens. A capability with no spec file SHALL be shown as missing, and a spec that cannot be read SHALL show its error.

**Why:** A worker reads its plan through the same file the lead wrote, so the panel must show the file rather than a summary of the worker's brief; and the requirement it is implementing is only useful next to the specification it changes. Reading a spec when its fold opens keeps the panel cheap on a plan that touches many capabilities. Missing and unreadable are separate states because an absent spec is a planning mistake to fix, while a read failure is a transient condition to retry.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC 86a80b04 "Mnemo2 worker panel has a Plan tab with the full plan and the current specs it changes"; `worker-lifecycle` owns the worker record the tab is opened from

#### Scenario: Reading the worker's plan
- **WHEN** the user opens the Plan tab of a running worker
- **THEN** the tab names the worker's step
- **AND** shows the plan's goal, spec changes, acceptance scenarios and steps

#### Scenario: A capability with no spec
- **WHEN** one of the plan's spec changes names a capability with no spec file
- **THEN** that capability's fold says the spec is missing
- **AND** the other capabilities still render
