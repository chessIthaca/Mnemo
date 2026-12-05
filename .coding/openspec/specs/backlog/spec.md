# Backlog

## Purpose
The project's idea list in `.coding/backlog.jsonl` and the Backlog tab beside the plan board: adding, editing, reordering, deferring, finishing and removing an idea; the plan an in-flight idea was dispatched as; soft deletes as tombstones; the detail bar an idea must clear before it is handed to a model; and the "Plan this" handoff that turns an idea into a plan, with no second dispatch path. `plan-board` owns the plan an idea becomes and the spec-impact gate on creating it; `plan-cards` owns the Plans page layout and the saved width of the column the backlog sits in; `skills` (deferred) owns whether the backlog tool is always available; this capability owns the ideas, their file and their status.

## Requirements

### Requirement: The backlog file is the source of truth and every write starts from disk
A project's ideas SHALL live in `.coding/backlog.jsonl`, and every host command that reads or mutates them SHALL open the store from that file on disk first and return the list it wrote. A window SHALL take the list the host returns and the host's backlog-changed event rather than keeping an editable copy of its own.

**Why:** The backlog is edited from two windows, by the agent's backlog tool and by a hand edit in an editor, so a store loaded once at startup and written back later silently erases whatever was added in between — the shape of the 2026-08-31 lost-idea report. Opening the file per command makes the file the only state that exists; the window then renders what the host wrote instead of a copy it could push back over newer ideas. That single rule is what lets several worktrees share one idea list.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the fresh-open-per-command design in `src-tauri/src/mnemo2/backlog.rs:7-23` and the kernel store `src/app/backlog.rs`

#### Scenario: An idea is added while a window is open
- **WHEN** the agent's backlog tool adds an idea while the Backlog tab is open
- **THEN** the host answers the tab with the list that includes the new idea
- **AND** the tab shows it without re-reading the file itself

#### Scenario: Two writes in a row
- **WHEN** the user edits an idea and then removes another
- **THEN** both commands open the current file first
- **AND** neither write drops the other command's change

### Requirement: An idea's status follows the plan dispatched for it
An idea's status SHALL be one of pending, in flight, done, failed or cannot-resolve, and a transition SHALL be refused when it is not among the current status's allowed destinations: pending to in flight, done, failed or cannot-resolve; in flight to done, failed, cannot-resolve or back to pending; any finished status back to pending. "Plan this" SHALL stamp the idea in flight, a complete plan SHALL mark its idea done, an abandoned plan SHALL mark it failed, and the tab SHALL NOT offer to change the status of an idea that is with the lead.

**Why:** The status is how a person trusts the list: an idea sitting in flight is work in progress, and one showing done is work already delivered, so a status the user can set freely would turn the list into a second, unverified progress report. Tying the transitions to the plan's own life means the list can only say what actually happened — the plan completed, or the lead abandoned it. The finished-to-pending transition stays open because re-opening an idea is legitimate; the in-flight item's checkbox is disabled because its state is the lead's to finish.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the transition table and statuses in `src/app/backlog.rs:300-340`; the plan-completion and abandonment stamps in `src/app/tool/workflow/backlog.rs` and BUG backlog 45dcf577

#### Scenario: A plan completes
- **WHEN** the plan an in-flight idea became is completed
- **THEN** the idea's status becomes done
- **AND** the tab shows it under finished

#### Scenario: An illegal jump
- **WHEN** a command asks to move a done idea straight to in flight
- **THEN** the transition is refused
- **AND** the refusal names the destinations the current status allows

#### Scenario: The checkbox of an idea with the lead
- **WHEN** an idea is in flight
- **THEN** its done checkbox is disabled
- **AND** the row is marked as with the lead

### Requirement: A removed idea is a tombstone, purged after 30 days
Removing an idea SHALL soft-delete it: its id, status and position stay in the file with a deletion timestamp and its text is cleared, so the item is no longer listed but its removal is still visible. Opening the store SHALL purge tombstones older than 30 days, and reading the file SHALL collapse duplicate ids with the first occurrence winning.

**Why:** `.coding/backlog.jsonl` merges across worktrees with git's union driver, and a vanished line would read as lost work — the shrink this rule answers (HOW d10adf3a) was routinely mistaken for a clobber. A tombstone keeps the deletion in the file's history and keeps a union merge safe, while the 30-day purge stops the file from growing forever. First-wins on duplicate ids means a union merge can never count one idea twice or drop it.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · HOW d10adf3a (a shrinking backlog.jsonl is the 30-day purge, not lost work); `PURGE_AFTER_SECS` and the first-wins read in `src/app/backlog.rs:52-53,360`

#### Scenario: Removing an idea
- **WHEN** the user confirms Remove on a queued idea
- **THEN** the idea leaves the tab
- **AND** the file keeps its id and a deletion timestamp with no text

#### Scenario: A month later
- **WHEN** the store opens 31 days after an idea was removed
- **THEN** the tombstone is purged from the file

#### Scenario: Duplicate ids after a merge
- **WHEN** the file carries the same idea id twice
- **THEN** only the first occurrence is kept
- **AND** the idea is neither lost nor counted twice

### Requirement: An idea is a headline plus a body that clears the detail bar
Adding an idea SHALL be refused unless it carries a nonempty headline of at most 100 characters and a body, and unless that body holds at least 160 characters and at least one file-path-like token or an explicit no-code marker. The refusal SHALL name the rule, state what the body must carry, and leave the file unchanged; items already in the file SHALL NOT be re-validated.

**Why:** An idea is dispatched to whatever model and effort are configured, and a terse body leaves a lesser-reasoning session re-deriving context, guessing paths and fixing the wrong thing — that is the failure the detail bar answers (REVIEW 611a39c9). The bar is structural (a length floor plus a path-shaped token) because a semantic check has to be re-explained to the caller on every rejection, while a path token is something the caller can simply add. Existing items are grandfathered so tightening the bar never invalidates a list a project already carries.

**Decisions:**
- The path/marker vocabulary is shared with the plan resumability gate, so an idea and a plan step are held to the same bar and rejected with the same message.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · REVIEW 611a39c9 (the detail-bar review) and `normalize_item_text` in `src/app/backlog.rs:140-211`

#### Scenario: A too-terse idea
- **WHEN** an agent adds an idea whose body is a single sentence with no file path
- **THEN** the add is refused with a message naming the detail bar
- **AND** the file is unchanged

#### Scenario: A research idea
- **WHEN** an idea's body is long enough and carries a no-code research marker
- **THEN** the add succeeds without a file path

### Requirement: An in-flight idea names its plan by title and id
When an idea is dispatched, the store SHALL record the plan's id and the plan's title as read from the plan file's `# Plan:` heading, and the tab SHALL show that title beside the first eight characters of the id, falling back to the id alone when no title was stamped. The recorded title SHALL survive the plan's completion.

**Why:** A backlog item whose only link is a raw plan id is unusable once the sha in the header no longer means anything to the reader; this is the regression SPEC 2b58742d fixed. Copying the title at dispatch time rather than resolving it at render time means the idea still names its plan after the plan has been archived or the tab opened on a project that no longer has the file. The fallback keeps pre-change items readable rather than blank.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC 2b58742d "backlog plan chip — plan title + short id replace the raw sha headline"; `plan_title` and `plan_id` on `src/app/backlog.rs:280-296`

#### Scenario: A dispatched idea
- **WHEN** the lead dispatches an idea whose plan file is titled "Fix the settings save"
- **THEN** the idea's row shows "Fix the settings save" and the plan's short id
- **AND** the title is still shown after the plan completes

#### Scenario: An item dispatched before titles were recorded
- **WHEN** an in-flight item carries a plan id and no title
- **THEN** the row falls back to the short id

### Requirement: Plan this hands the idea to the lead and nothing else dispatches
The Backlog tab's Plan this SHALL set the idea in flight and deliver it to the open lead — as a prefixed team notice to an attached external lead, as a plain user message to the in-app lead — and SHALL confirm which idea was sent. The backlog SHALL NOT dispatch work itself: there is no Run-All loop, timer or queue, and an idea becomes work only through the plan the lead creates on the board.

**Why:** Run-All was removed, and with it the failure it carried: a per-item checkpoint that landed on `main` because no branch guard ran before it (BUG ad81eb38). The replacement is a single handoff — the idea becomes an ordinary request to the lead, and the lead plans and dispatches it through the board like any other work. That keeps one dispatch path, one place where a branch is chosen, and one record of what is running: an idea in flight is an idea somebody planned, not a queue the app drained on its own.

**Decisions:**
- The plan board is the one home of in-flight work; the backlog hands an idea over and keeps no dispatch loop of its own.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `src-tauri/src/mnemo2/backlog.rs:25-32` ("Nothing else dispatches"); the removed Run-All requirements (SPEC 69c7249c, BUG ad81eb38) were dropped because `run_all_dispatch_next` and the Run-All tool no longer exist

#### Scenario: Planning an idea
- **WHEN** the user presses Plan this on a queued idea
- **THEN** the idea becomes in flight
- **AND** the lead receives a message quoting the idea
- **AND** the tab confirms which idea was sent

#### Scenario: Nothing drains the list by itself
- **WHEN** the app sits idle with queued ideas
- **THEN** no idea is dispatched
- **AND** no checkpoint commit is made

### Requirement: The Backlog tab edits, reorders, defers and finishes ideas
The Backlog tab SHALL group ideas into queued, with the lead and finished, with deferred ideas marked and their text dimmed, and SHALL let the user add an idea, edit or remove a queued idea, move a queued idea up or down, mark an idea deferred or not deferred, and tick a queued or finished idea done or not done. Every one of those actions SHALL go through the host and take the returned list as the new state.

**Why:** The backlog is where a person records an idea mid-work, so the operations are the ones that need no thought: capture, reorder, park (defer) and finish. Deferring rather than deleting is what keeps the list honest — an idea nobody will do now is still an idea, and removing it loses it. Routing every action through the host is the same rule as the first requirement seen from the UI side: a tab that mutated its own array would be the clobber waiting to happen.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC 39af63f1 (the backlog column with done checkboxes); add/edit/reorder/defer/remove in `mnemo2/src/components/BacklogSection.svelte:143-190`

#### Scenario: Parking an idea
- **WHEN** the user defers a queued idea
- **THEN** the idea stays in the queued group with a Deferred badge
- **AND** its text is dimmed
- **AND** pressing Undefer restores it

#### Scenario: Finishing an idea by hand
- **WHEN** the user ticks a queued idea done
- **THEN** the idea moves to the finished group
- **AND** unticking it returns it to pending

#### Scenario: Reordering
- **WHEN** the user moves a queued idea down
- **THEN** the host stores the new order
- **AND** the tab renders the order the host returned
