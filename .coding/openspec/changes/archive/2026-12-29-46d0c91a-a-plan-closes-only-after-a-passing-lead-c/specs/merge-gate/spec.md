## ADDED Requirements

### Requirement: The merge that leaves a plan waiting only on its lead check starts it
When a merge ticks a step and leaves its plan with every step done except at most an Integration check step, and the plan's close needs a lead check that no recorded pass covers, Mnemo SHALL start the lead check itself and say so in the merge notice; when a lead check is already running the notice SHALL say that another follows; when the lead check cannot start the notice SHALL say why and name team_run_checks.

**Why:** With the lead check required for every plan that merged code, waiting for the lead to start it would cost a call on every plan, while the merge that completes the plan is exactly when it is due. Extending the Integration check auto-start keeps one rule for both cases; starting a lead check after every merge was rejected because a mid-plan pass is outdated by the next merge.

#### Scenario: The last merge starts the lead check
- **WHEN** the only step of a one-step plan merges
- **WHEN** the plan's close needs a lead check
- **THEN** the merge notice says Mnemo started the lead check
- **AND** its pass closes the plan

#### Scenario: A docs-only plan starts none
- **WHEN** the last merge of a plan whose merges changed Markdown files only lands
- **THEN** no lead check starts
- **AND** the plan closes at the merge

## MODIFIED Requirements

### Requirement: A merge notice leads with the board outcome
The lead notice a merge sends SHALL put the step's done line, the plan's closed or cannot-close line and the line saying Mnemo started the plan's lead check before the review summary, and SHALL shorten the review summary to at most 160 characters; the plan's Progress line SHALL keep the full merge outcome.

**Why:** The merge notice opened with an unbounded review summary, so the line saying whether the plan closed or what blocks it fell past the ~500 characters Claude Code's Monitor shows, and the lead had to call plan_show to learn it. Leading with the board outcome and bounding the summary keeps the actionable part visible while the plan's Progress keeps the full record. Since the last merge of a plan that merged code now usually leaves the plan waiting on its lead check, the line saying that check started is part of the board outcome too.

#### Scenario: The close is visible
- **WHEN** the last step of a plan whose merges changed Markdown files only merges with a 600-character review summary
- **THEN** the notice's first 500 characters say the step is done and the plan is closed
- **AND** the review line is at most 160 characters plus its label

#### Scenario: The wait is visible
- **WHEN** the last step of a plan that merged code merges with a 600-character review summary
- **THEN** the notice's first 500 characters say the step is done, why the plan cannot close yet and that Mnemo started the lead check

