# llm-trace

## Purpose
What the Trace tab records for every model call the engine makes, the lead's and each worker's alike: attribution, phase timings, live status and agent scoping, so calls can be inspected, filtered and exported.

## Requirements

### Requirement: Every model call is traced with attribution
The Trace tab SHALL record every model request and response the engine makes — the lead's and every worker's alike — with full attribution (actor kind, agent name, worker id, plan and step), phase timings, token usage and cost, and SHALL keep them queryable by agent, model, status, purpose and time, and exportable.

**Why:** Every cost and latency question starts with "which call": which agent, plan, step, model and purpose burned the tokens. Without attribution the trace is a list of anonymous calls and the charts cannot be scoped to anything, so each recorded request carries the actor kind, agent name, worker id, plan and step alongside phase timings, usage and cost. The rows stay queryable and exportable because the tab is read after the fact, not only while a call is live.

**History:**
- 2026-11-05 · added · plan fdc334b4 "Trace tab: Lead-default agent dropdown scoping the top evolution charts" · The Trace tab SHALL record every model request and response the engine makes — the lead's and every worker's alike —… · [change](../../changes/archive/2026-11-05-fdc334b4-trace-tab-lead-default-agent-dropdown-sco/)

#### Scenario: A worker's call appears with its attribution
- **WHEN** a worker makes an LLM call
- **THEN** the trace list shows the call with the worker's name, plan and step

#### Scenario: Calls are filterable
- **WHEN** the user filters by agent, model, status, purpose or time
- **THEN** only matching calls remain in the list and the charts

### Requirement: Non-overlapping phase segments
The phase bar SHALL draw non-overlapping segments — Setup (containing Compaction), Upload, Server wait, Generation (containing Reasoning and Stall), Retry wait and Tools — and SHALL render Connect and First token as metric chips rather than bar segments. For SSE providers, response headers arrive with the first chunk, so Server wait carries the server's queue and prefill.

**Why:** The bar answers "where did the time go" only if its segments partition the call: an overlapping segment double-counts a window and the segments then sum past the call's own duration. Setup containing Compaction and Generation containing Reasoning and Stall let one reader see the top-level split and another the detail without a second chart. Connect and First token are points in time, not durations, so they are chips; on SSE providers the response headers arrive with the first chunk, which is why Server wait carries the server's queue and prefill rather than a measured time to first byte.

**History:**
- 2026-11-05 · added · plan fdc334b4 "Trace tab: Lead-default agent dropdown scoping the top evolution charts" · The phase bar SHALL draw non-overlapping segments — Setup (containing Compaction), Upload, Server wait, Generation… · [change](../../changes/archive/2026-11-05-fdc334b4-trace-tab-lead-default-agent-dropdown-sco/)

#### Scenario: The bar decomposes a call
- **WHEN** a call has prep, upload, server and generation windows
- **THEN** the bar shows those segments in order with no overlap and no double-counted window

#### Scenario: Legacy rows collapse absent segments
- **WHEN** a row predates the upload and server stamps
- **THEN** those segments collapse and the bar renders without NaN

### Requirement: Finer live statuses
An in-flight call SHALL derive its live status from its stamped fields — preparing, uploading, waiting for first token, streaming, or stalled — and terminal calls SHALL classify as complete, failed, cancelled or guard-cut.

**Why:** One "calling" status hid the difference between a call stuck uploading a large prompt and one stalled mid-stream — from the outside they look the same, and only one of them is worth cancelling. Deriving the status from the stamps the call already carries means there is no second state to keep in sync with them, and terminal calls are classified explicitly so a failed or guard-cut call is never read as complete.

**History:**
- 2026-11-05 · added · plan fdc334b4 "Trace tab: Lead-default agent dropdown scoping the top evolution charts" · An in-flight call SHALL derive its live status from its stamped fields — preparing, uploading, waiting for first token,… · [change](../../changes/archive/2026-11-05-fdc334b4-trace-tab-lead-default-agent-dropdown-sco/)

#### Scenario: The ladder walks a live call
- **WHEN** a polled row gains its stamps
- **THEN** the status walks uploading, then waiting for first token, then streaming

#### Scenario: A stalled stream is visible
- **WHEN** a streaming call goes silent past the stall threshold
- **THEN** its status shows stalled

### Requirement: Agent scoping with Lead default
The Trace tab SHALL offer an agent dropdown listing Lead first, every observed worker, and All, SHALL default it to Lead, and SHALL scope both the call list and the top Insights charts to the selected agent's calls.

**Why:** The tab first showed every call the engine made in one stream, so the lead's own calls were lost among its workers'. The user asked (2026-11-05) for a Lead default with workers selectable and the top charts following the choice, because the question behind most visits is how the lead's own tokens and time evolved. All stays available for the cross-agent view of a whole run.

**History:**
- 2026-11-05 · added · plan fdc334b4 "Trace tab: Lead-default agent dropdown scoping the top evolution charts" · The Trace tab SHALL offer an agent dropdown listing Lead first, every observed worker, and All, SHALL default it to… · [change](../../changes/archive/2026-11-05-fdc334b4-trace-tab-lead-default-agent-dropdown-sco/)

#### Scenario: The tab opens on the Lead
- **WHEN** the trace opens with no saved preference
- **THEN** the dropdown shows Lead selected and the charts show only the Lead's calls

#### Scenario: A worker is selectable
- **WHEN** the user picks a worker from the dropdown
- **THEN** the list and charts show only that worker's calls

### Requirement: Steering notes are counted in the Trace tab
The Trace tab SHALL show, for the current app run and across the lead and every worker, how often each steering note in a tool result was shown and how often the agent's next call followed it, plus file edits made with file tools versus through the shell.

**Why:** Steering notes exist to make agents use memory and the graph instead of grep, and there was no way to tell whether they worked: a note that is shown and never followed costs context and changes nothing. Counting shown and followed per note kind turns the mechanism into something measurable, and the file-tool-versus-shell edit count measures the other standing rule, that files are changed with the file tools. Both are scoped to the current app run so the numbers describe the steering in use, not an accumulated history nobody can act on.

**History:**
- 2026-11-11 · added · plan 09d6fe1f "Port Mnemo1's remaining app features to Mnemo2" · The Trace tab SHALL show, for the current app run and across the lead and every worker, how often each steering note in… · [change](../../changes/archive/2026-11-11-09d6fe1f-port-mnemo1-s-remaining-app-features-to-m/)

#### Scenario: Notes were shown
- **WHEN** the agents received steering notes in tool results during this app run
- **WHEN** the user opens the Trace tab's Insights
- **THEN** each note kind that was shown appears with how often it was shown and followed
- **AND** the total followed share is shown as a percentage

#### Scenario: No notes yet
- **WHEN** no steering note fired during this app run
- **WHEN** the user opens the Trace tab's Insights
- **THEN** the section says there are no steering notes yet this run

### Requirement: Spec drift checks are recorded with their own purpose
Every spec drift model call SHALL be recorded with the system actor, the id of the plan it checks and the spec_drift purpose, and the Trace tab SHALL offer that purpose as a filter labelled 'Spec drift check'.

**Why:** The drift calls were recorded unattributed — 79 of them between 2026-12-04 and 2026-12-09 with no actor, plan or purpose — so their latency and cost could not be told apart from other calls, and the question whether the drift check is worth its wait could only be answered by guessing which anonymous rows were drift calls.

**History:**
- 2026-12-10 · added · plan dc48fb30 "Spec drift preview off the lead's path: background notice, spec parts, current text only, traced calls" · drift calls carry the spec_drift purpose and their plan id · [change](../../changes/archive/2026-12-10-dc48fb30-spec-drift-preview-off-the-lead-s-path-ba/)

#### Scenario: A drift call is attributed
- **WHEN** a plan close or a preview runs a model drift check
- **THEN** the trace row has actor kind system, purpose spec_drift and the plan's id

## History

- 2026-12-10 · plan dc48fb30 "Spec drift preview off the lead's path: background notice, spec parts, current text only, traced calls" · added "Spec drift checks are recorded with their own purpose" — drift calls carry the spec_drift purpose and their plan id · [change](../../changes/archive/2026-12-10-dc48fb30-spec-drift-preview-off-the-lead-s-path-ba/)
