# Lead session

## Purpose
The lead's own conversation in Mnemo2: the session the window drives from one event channel, the transcript that survives a restart, the prompt that becomes a steer while a turn runs, the tool cards that follow one call from announcement to result, and the switches — model, effort, compaction, new conversation — that never need an app restart. Team dispatch, worker lifecycle and the board are other capabilities; this one is the loop between the operator and the lead.

## Requirements

### Requirement: The lead conversation survives a restart, for its own project
The lead runtime SHALL persist `lead.json` in Mnemo2's state directory with the transcript, the selected model and the reasoning effort; opening the runtime SHALL restore them when the same project is opened again; and it SHALL refuse a saved state whose recorded workspace root is not the canonical path of the project being opened. A saved model that is no longer in the configured model list SHALL be ignored in favour of the configured default and then the first configured model, and a saved effort SHALL be restored only together with that model and only while the model still lists it.

**Why:** A restart used to start the lead from an empty conversation, so the operator lost the reasoning that led to the work on the board. One state file is shared by every project the app opens, so the transcript is only safe to restore when it belongs to the same checkout: the canonical workspace root is that identity, and a foreign or identity-less file is refused rather than grafted onto another project. The model and the effort travel with the transcript because resuming on a different model silently changes how the conversation continues, and an effort the model no longer accepts would be rejected on the first request.

**Decisions:**
- The project identity is the canonicalized workspace root, so a symlinked or differently-cased path to the same checkout restores the same conversation (runtime.rs:200-223).
- The effort is restored only with the model that saved it and only while the model still accepts it, so an endpoint change that drops an effort drops the saved effort with it (runtime.rs:443-455).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `PersistedLead`/`LeadPersistence` and the restore path in `src-tauri/src/mnemo2/runtime.rs:180-240,411-455`; `LEAD_STATE_FILE` at `runtime.rs:47`

#### Scenario: Reopened on the same project
- **WHEN** the app is opened again on the project the lead was talking about
- **THEN** the transcript, the selected model and the effort come back
- **AND** the conversation continues where it stopped

#### Scenario: A state file from another project
- **WHEN** the saved file records another project's root, or records none
- **THEN** the open fails with a refusal naming the project mismatch
- **AND** the other project's conversation is not loaded

#### Scenario: A model that is no longer configured
- **WHEN** the saved model is not in the configured model list any more
- **THEN** the configured default model is selected instead
- **AND** a saved effort is not restored with it

### Requirement: One event channel carries a turn, and a stale envelope never touches a newer session
Every lead event SHALL be delivered on the `mnemo2://lead-event` channel from a bus that holds at least 512 events for a slow consumer; the host SHALL forward only events belonging to the lead's own session out of the engine bus it shares with worker sessions; a consumer that fell behind SHALL skip what it missed and keep the stream rather than end it; and the window SHALL ignore an envelope whose session generation is older than the one it is rendering, taking the snapshot's transcript as the truth when it has nothing to render.

**Why:** The engine bus carries the lead's events and every worker's, so a forwarder that trusted it would let a worker's tool output drive the lead's transcript. That bus is also the lead's only event stream: a window that was hidden or reloading misses events, and the honest answer is to skip the gap and resync from the snapshot instead of tearing down the stream. A generation makes the resync safe — after a model switch or a new conversation the old session can still emit, and its events must not land in the new transcript.

**Decisions:**
- A lagging consumer skips what it missed instead of ending the lead's only event stream, and the snapshot is the resync path (`EVENT_BUFFER` and the `Lagged` arm of `pump_events`, runtime.rs:49-50, 1767-1830).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `LEAD_EVENT_CHANNEL` and the generation/snapshot fields in `src-tauri/src/mnemo2/runtime.rs:41,104-118,456-461`, `pump_events` at `runtime.rs:1767`; `applyLeadEvent`/`leadEntriesFromTranscript` in `mnemo2/src/lib/leadState.ts`

#### Scenario: A worker session on the same bus
- **WHEN** a worker's session emits an event while the lead is running
- **THEN** it is not forwarded to the window as a lead event

#### Scenario: The window missed events while hidden
- **WHEN** the window is shown again after missing events
- **THEN** it renders the snapshot's transcript and continues from the next delivered event
- **AND** no event is rendered twice

#### Scenario: An envelope from the previous session
- **WHEN** an event arrives tagged with an older session generation
- **THEN** the window ignores it

### Requirement: A prompt sent while the lead is busy becomes a steer
A prompt SHALL start a turn when the lead is idle and SHALL be queued as a steer, with its text and its images, when the lead is busy; a submission carrying neither text nor images SHALL be refused; and a prompt the session rejects SHALL clear the busy flag and the team's lead-busy gate.

**Why:** The operator often types the next instruction while the lead is still working. Aborting the turn to take it throws away the work, and dropping it silently loses the instruction, so the kernel takes it as a steer at the next safe turn boundary. The busy flag is not only the window's spinner: it is the team's lead gate, so a prompt rejected before any turn started leaves it armed unless the refusal path clears it — and then every later merge stays refused for a lead that is not actually busy.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `send_prompt` and its steer branch in `src-tauri/src/mnemo2/runtime.rs:850-914`; the busy flag as the team gate in `runtime.rs:1740-1756`

#### Scenario: A prompt during a running turn
- **WHEN** a prompt arrives while the lead is working
- **THEN** it is queued as a steer and no second turn starts
- **AND** the window shows it as pending

#### Scenario: An empty submission
- **WHEN** a prompt carries neither text nor images
- **THEN** it is refused

#### Scenario: The session rejects the prompt
- **WHEN** the session refuses the prompt
- **THEN** the busy flag and the team's lead-busy gate are cleared

### Requirement: A tool card follows one call from announcement to result
The window SHALL create one card per tool-call id, attach the streamed argument fragments and the live output to the card of the call that produced them, start the card's clock when its execution actually begins, and finalize it once with the result; a result for a call whose start was never seen SHALL still produce a card, and a fragment arriving after the result SHALL leave the finished card unchanged.

**Why:** A batch of calls is announced while the model is still streaming, but the engine runs them one at a time, so a clock started at announcement charged each later card with the queue time of the calls before it — timings read as if every call were slow. Live output belongs to the card of the call that produced it, keyed by call id, because a batched call's output must not land on its neighbour's card. A dropped start event must not lose the result: the operator still needs to see what ran.

**Decisions:**
- Card identity is the tool-call id; the stream index only matches argument fragments to a card created from the announcement (leadState.ts `startToolEntry`/`appendToolArguments`/`startToolExecution`/`finishToolEntry`).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the card reducers in `mnemo2/src/lib/leadState.ts:198-334` and the live-output sink in `src/agent/dispatch.rs:622-627`

#### Scenario: A batch announced before it runs
- **WHEN** three calls are announced together and the second begins running
- **THEN** the second card's clock starts then, not at the announcement

#### Scenario: A chunk after the result
- **WHEN** live output for a call arrives after its result
- **THEN** the finished card is unchanged

#### Scenario: A result without a visible start
- **WHEN** a result arrives for a call whose start the window never saw
- **THEN** a result-only card appears for that call

### Requirement: The model, the context and the conversation switch without a restart
`lead_set_model` SHALL accept only a configured model and, when an effort is given, only an effort that model lists; `lead_compact` SHALL compact the context, and a compact requested while the lead is busy SHALL be queued behind the running turn instead of refusing it; `lead_new_conversation` SHALL start an empty transcript on the current model and effort; and every one of these switches SHALL be refused while a turn is running, SHALL advance the session generation, and SHALL restore the previous session when the replacement cannot start or the transcript cannot be saved.

**Why:** The headless command surface has no in-place model change and no reset that also clears the saved transcript, so the runtime saves its snapshot, closes the session and resumes a fresh one. That sequence can fail halfway, and the failure has to leave the operator where they were: the old session is put back, the generation is not advanced, and the refusal says what could not be done. The generation bump is what keeps the old session's trailing events out of the new conversation.

**Decisions:**
- A model switch is save-snapshot → close → respawn on the new model with the same transcript; the generation advances only after the new session started and its snapshot saved (runtime.rs:984-1059).
- A model and an effort are validated against the configured model list before the old session is touched (runtime.rs:989-1005).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `set_model`/`compact`/`new_conversation`/`interrupt` in `src-tauri/src/mnemo2/runtime.rs:917-1100`, with the rollback at `runtime.rs:1020,1038-1041`

#### Scenario: A model switch during a turn
- **WHEN** a model switch is requested while a turn runs
- **THEN** it is refused and the running turn continues

#### Scenario: An effort the model does not list
- **WHEN** a switch names an effort the selected model does not list
- **THEN** it is refused with a message naming the accepted efforts

#### Scenario: The replacement session fails to start
- **WHEN** the respawn on the new model fails
- **THEN** the previous session is live again
- **AND** the generation has not advanced

#### Scenario: A new conversation
- **WHEN** a new conversation is started
- **THEN** the transcript is empty and the model and effort are unchanged
