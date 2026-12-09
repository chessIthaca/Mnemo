## ADDED Requirements

### Requirement: Spec changes are previewed for contradictions when they are written
When plan_create or plan_update records spec deltas or spec edits, its result SHALL list the statements of the touched specs that the plan's spec changes contradict, found by the same check the close-time drift pass runs, as an advisory that refuses nothing and records no finding; a spec whose check does not finish within 30 seconds SHALL be named as not checked. The close-time drift pass SHALL still gate the close.

**Why:** Spec contradictions surfaced only when a plan tried to close, which cost the FactoryGame lead three extra rounds and cost this project a blocked close on the keychain plan, although everything the check needs exists as soon as the spec changes are written. Running the same check at write time as an advisory lets the lead fix the spec text before work starts, while keeping the close gate as the authority. Persisting the early findings as blocking d-ids was rejected: it would block closes on findings the lead already fixed through later edits.

#### Scenario: A contradiction is previewed
- **WHEN** plan_update adds a spec edit that contradicts a sentence in the touched spec
- **THEN** the result lists that sentence under 'Spec drift preview'
- **AND** no spec finding is recorded
- **AND** the close still blocks on it until it is fixed

#### Scenario: No spec changes, no preview
- **WHEN** plan_update records only progress
- **THEN** no drift check runs

### Requirement: A passing lead check ticks the Integration check step
When a lead check passes at a tip that contains every merge commit Mnemo still records for an open plan, at least one, and every other step of that plan is done, Mnemo SHALL tick the plan's undone Integration check step with a Progress line naming the lead check and its tip, SHALL try to close the plan, and SHALL say so in the lead check's notice. A failing lead check, a tip missing one of the plan's merges, or another undone step SHALL leave the step open.

**Why:** Mnemo adds an Integration check step whenever steps run in parallel, and the lead then repeats a full check run that Mnemo already did on the combined tree; the FactoryGame lead and this project both hit this on 2026-12-08. A passing lead check on a tip containing every merge of the plan is exactly the combined-result evidence the step asks for. Ticking from a merge train was rejected because a train runs before its members are merged into the lead branch.

#### Scenario: The step ticks itself
- **WHEN** every step but the Integration check is done
- **WHEN** a lead check passes at a tip containing every merge of the plan
- **THEN** the Integration check step is done with a Progress line naming the lead check
- **AND** the plan closes and the notice says so

#### Scenario: A missing merge keeps it open
- **WHEN** a lead check passes at a tip that lacks one of the plan's merges
- **THEN** the Integration check step stays open

