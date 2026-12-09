## MODIFIED Requirements

### Requirement: A passing lead check ticks the Integration check step
When a lead check passes at a tip that contains every merge commit Mnemo still records for an open plan, at least one, and every other step of that plan is done, Mnemo SHALL tick the plan's undone Integration check step with a Progress line naming the lead check and its tip, SHALL try to close the plan, and SHALL say so in the lead check's notice. A failing lead check, a tip missing one of the plan's merges, or another undone step SHALL leave the step open. When a merge ticks a step and leaves a plan's Integration check step as its only undone step, Mnemo SHALL start that lead check itself and say so in the merge notice; when a lead check is already running, Mnemo SHALL start one more after that check has finished and ticked what it covered, as long as an Integration check step is still open; when the lead check cannot start, the merge notice SHALL say why.

**Why:** Mnemo adds an Integration check step whenever steps run in parallel, and the lead then repeats a full check run that Mnemo already did on the combined tree; the FactoryGame lead and this project both hit this on 2026-12-08. A passing lead check on a tip containing every merge of the plan is exactly the combined-result evidence the step asks for. Ticking from a merge train was rejected because a train runs before its members are merged into the lead branch. Waiting for the lead to start that check still cost a call and a reminder, while the merge that leaves only the Integration check step is exactly when the check is due, so Mnemo starts it then; a check already running is followed by at most one more, so a plan it covered is never checked twice.

#### Scenario: The step ticks itself
- **WHEN** every step but the Integration check is done
- **WHEN** a lead check passes at a tip containing every merge of the plan
- **THEN** the Integration check step is done with a Progress line naming the lead check
- **AND** the plan closes and the notice says so

#### Scenario: A missing merge keeps it open
- **WHEN** a lead check passes at a tip that lacks one of the plan's merges
- **THEN** the Integration check step stays open

#### Scenario: The last merge starts the lead check
- **WHEN** a merge leaves a plan's Integration check step as its only undone step
- **THEN** the merge notice says Mnemo started the lead check
- **AND** the lead check's pass ticks the step and closes the plan

#### Scenario: A running lead check defers it
- **WHEN** a lead check is already running when that merge lands
- **THEN** the merge notice says another lead check follows
- **AND** Mnemo starts one more lead check after the running one has finished its own tick

