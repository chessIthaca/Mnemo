## ADDED Requirements

### Requirement: Workers see the plan's spec edits
A worker's plan brief SHALL include the plan's spec_edits (capability, section, change note) next to its spec deltas.

**Why:** Spec prose edits are part of the plan's intended behaviour; a worker that cannot see a Purpose rewrite may implement against the old wording or try to edit spec.md by hand, which the merge gate now refuses.

#### Scenario: A brief lists spec edits
- **WHEN** a plan carries a Purpose spec_edit and a worker is dispatched
- **THEN** the worker's brief names the capability, the section and the change note

