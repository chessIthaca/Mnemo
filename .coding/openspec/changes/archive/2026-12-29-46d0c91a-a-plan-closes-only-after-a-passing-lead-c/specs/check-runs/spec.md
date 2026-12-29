## ADDED Requirements

### Requirement: A passing lead check counts for every plan whose merges it holds
When a lead check passes at a tip, Mnemo SHALL record the pass on every open plan whose landed merges, at least one, the tip contains, and SHALL then try to close each such plan whose steps are all done, adding the close or the reasons it cannot close yet to the lead check's notice; a plan the Integration check tick already tried SHALL NOT be tried twice. A failing lead check SHALL record nothing. When a lead check ends and a merge asked for another, Mnemo SHALL start one more while any open plan still has a lone Integration check step or waits only on a lead check.

**Why:** The close gate needs a durable record of the pass: the check activity keeps only recent runs in memory, so a restart between the pass and the close would lose the evidence. Recording on every covered plan rather than only the plan whose merge started the run lets one lead check serve plans that finished together, and trying the close at once means the lead does not have to call plan_step_done only to retry it.

**Decisions:**
- The record is written without the merge lock, because the close compares merges itself; only the close attempt holds the merge lock, as the Integration check tick does.

#### Scenario: One lead check serves two plans
- **WHEN** two plans have every step done and their merges in the lead tip
- **WHEN** a lead check passes
- **THEN** both plans record the pass
- **AND** both plans close and the notice says so

#### Scenario: A failing lead check records nothing
- **WHEN** a lead check fails
- **THEN** no plan records a pass
- **AND** no plan closes

