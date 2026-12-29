## ADDED Requirements

### Requirement: An attached external lead records a closing verification before a plan closes
While an external lead is attached, an implementation or bug_fixing plan that merged a worker change other than Markdown files SHALL close only when the lead has recorded a closing verification on it after its latest merge, saying which user scenarios and acceptance scenarios it ran end to end on the integrated tree and what it saw. The verification SHALL be stored with the plan's landed merges at the time it was recorded. A close without a verification, or with one recorded before a merge that landed since, SHALL be refused with a reason that says what to verify and that plan_step_done with closing_verification records it. Without an attached external lead the gate SHALL NOT apply.

**Why:** agent.md tells the lead to re-verify the user's scenarios end to end on the integrated tree before a plan closes and says passing tests alone do not close a plan, but nothing enforced it: a lead could close a plan on green checks without ever running what the user asked for, and the review report kept no trace of what was exercised. The in-app lead follows the same rule by prompt, so the gate applies only while an external lead is attached, as the knowledge nudge does.

**Decisions:**
- The verification is stored on the plan's board row with the merges it was made on; a merge that lands afterwards makes it stale.
- The text is checked for length only: whether it names real scenarios is left to the lead and to the review report that quotes it.

#### Scenario: The close waits for the verification
- **WHEN** an external lead is attached
- **WHEN** the only step of a one-step plan merges
- **THEN** the close is refused naming plan_step_done with closing_verification
- **AND** plan_step_done with plan_id and a closing_verification closes the plan once its lead check is recorded

#### Scenario: A verification before the last merge is stale
- **WHEN** the lead recorded a closing verification
- **WHEN** another merge of the plan lands
- **THEN** the close is refused saying the verification was recorded before the latest merge

#### Scenario: The in-app lead is not gated
- **WHEN** no external lead is attached
- **WHEN** a plan's last step merges and its lead check passed
- **THEN** the plan closes without a closing verification

