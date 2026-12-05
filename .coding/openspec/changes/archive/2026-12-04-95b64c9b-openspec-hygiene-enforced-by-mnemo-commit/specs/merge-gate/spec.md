## ADDED Requirements

### Requirement: Spec files change only through a plan
team_merge SHALL refuse a worker whose diff changes .coding/openspec/specs/**/*.md unless the worker's plan step declares each touched capability with a 'Spec edit: <capability> — <note>' line; a declared edit SHALL be recorded on the plan and named in the spec's History at close.

**Why:** Hand edits to spec prose bypass the History and archive trail, which is how FactoryGame's Purpose text and tables changed silently. Declared edits keep the escape hatch for bulk prose work while every change still gets a note and a History line.

#### Scenario: An undeclared spec edit is refused
- **WHEN** a worker's diff edits specs/monsters/spec.md and its step has no 'Spec edit: monsters' line
- **THEN** team_merge refuses and points to plan_update spec_edits

#### Scenario: A declared edit merges and is recorded
- **WHEN** the step declares 'Spec edit: monsters — roster table updated'
- **THEN** the merge proceeds and the plan's close History names the note

### Requirement: A merge under no spec impact confirms behaviour signals
When a worker's plan declared no spec impact and its diff adds public types or fields, changes a save-format version or adds keys to configured data files, team_merge SHALL refuse until the lead gives spec_impact_reason, SHALL record that reason as a plan decision with the signals, and SHALL then merge. Files owned by no capability SHALL be named as a warning in the merge result.

**Why:** Plans declared spec_impact none and still added public types, save-format bumps and data-file keys in FactoryGame, so behaviour changed with no spec trail. Asking at merge, when the diff is known, turns a planning-time guess into a checked decision with a recorded reason.

**Decisions:**
- Test files are not signals.
- A broken config or diff read never blocks a merge; the result says the check could not run.

#### Scenario: A new public type needs a reason
- **WHEN** a no-spec-impact plan's worker adds a pub struct and team_merge has no spec_impact_reason
- **THEN** the merge is refused and lists the signal

#### Scenario: The reason is recorded
- **WHEN** team_merge is retried with a spec_impact_reason
- **THEN** the plan gains a decision with the reason and the signals
- **AND** the merge proceeds

## MODIFIED Requirements

### Requirement: A merge train checks reviewed workers together
When a machine's check run frees after a wait and other local reviewed workers still wait for their missing checks, Mnemo SHALL put the reused train checkout on the lead tip, merge each waiting worker's tip into it in queue order, run the worker-scope checks once there — skipping the commands no member's merged files can affect, with no flake rerun — and, on a pass, record every command as passed on each member's own tip; on a failure it SHALL record nothing and let every member run alone in queue order. A worker whose tip conflicts with the train SHALL leave it and run alone next, and a remote worker SHALL never join a train.

**Why:** The machine runs one full check run at a time, so a queue of N reviewed workers used to cost N full runs even when their changes shared almost nothing. Merging the members into one throwaway checkout and running the battery once makes the queue cost one run for the ordinary case, and recording the result on each member's own tip keeps the merge gate's rule intact. A passing train satisfies only the checks gate; the review, findings and spec gates still apply to each member at its own merge.

**Decisions:**
- A train forms only at the moment a run's turn comes after a wait in line; a run that can start at once never waits for company.
- The train checkout is `<workspace>/.worktrees/check-train`, never a `pool-<n>` name, so the pool bookkeeping never counts, reuses or trims it.

#### Scenario: Several workers wait for checks
- **WHEN** a run's turn comes after a wait and two more local workers wait for their missing checks
- **THEN** their tips are merged into the train checkout in queue order
- **AND** the worker-scope checks run once there

#### Scenario: The train passes
- **WHEN** the train's run passes
- **THEN** each command is recorded as passed on each member's own tip
- **AND** no member's merge is refused for missing checks, while its other merge gates still apply

#### Scenario: The train fails
- **WHEN** the train's run fails
- **THEN** nothing is recorded on any member
- **AND** every member runs its checks alone, in queue order

#### Scenario: A member conflicts with the train
- **WHEN** a member's tip conflicts with the train checkout
- **THEN** that member leaves the train and runs alone next
- **AND** the other members stay in the train

