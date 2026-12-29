## ADDED Requirements

### Requirement: plan_step_done records a closing verification
The plan_step_done tool SHALL take an optional closing_verification of at least 40 characters after trimming, and its step SHALL be optional when closing_verification is given. It SHALL record the verification with the plan's current landed merges before it ticks a step, append it to the plan's Progress, say in its result that it was recorded, and then try the close as before. A shorter text SHALL be refused without ticking anything, and a call with neither step nor closing_verification SHALL be refused.

**Why:** The closing verification needs a call that the external lead already makes at the end of a plan and that tries the close, so recording it never costs a second call to retry the close. plan_step_done is that call; a plan_update field or a separate tool was rejected because neither tries the close. Making step optional covers a plan whose steps were all done by workers, where the lead has no step of its own to tick.

#### Scenario: Recording without a step
- **WHEN** the lead calls plan_step_done with plan_id and a 60-character closing_verification
- **THEN** the result says the closing verification was recorded
- **AND** the close is tried

#### Scenario: A short verification is refused
- **WHEN** plan_step_done carries a step and a closing_verification shorter than 40 characters
- **THEN** the call is refused
- **AND** the step stays undone

