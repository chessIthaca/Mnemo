## MODIFIED Requirements

### Requirement: Deleting a worker removes its record and releases its checkout
Deleting a worker SHALL cancel its queued or running check runs, then run the per-worker Git checks, then remove the record from `team.json` and release the checkout — deleting a legacy `agent-<id8>` worktree, detaching a pool checkout for reuse. A checkout Git will not let go yet SHALL be kept in the trash folder and swept later rather than left in place, and a checkout another worker still holds SHALL refuse deletion with a message naming the holder. A worker whose checkout cannot be inspected SHALL fail with its own error while the other workers of the same request are still deleted. Deleting a worker SHALL NOT delete the branch of a worker whose merge landed, which `merge-gate` owns.

**Why:** With team_delete the lead deletes workers in batches, often a whole abandoned plan at once, so one legacy checkout on a detached HEAD must not fail the entire batch, and a deleted worker must not leave a queued check run behind that later runs against a checkout that no longer exists. The per-worker Git checks still come first because a shared or locked checkout must be refused before anything is removed.

#### Scenario: A worker is deleted
- **WHEN** the lead deletes a worker whose checkout is free
- **THEN** the record leaves `team.json` and the checkout is released or removed
- **AND** the Mission Control list no longer shows the worker

#### Scenario: Git still holds the checkout
- **WHEN** Git refuses to remove a worker's checkout
- **THEN** the checkout is moved to the trash folder
- **AND** the worker's record is still removed

#### Scenario: The checkout is in use
- **WHEN** another worker still holds the checkout
- **THEN** the deletion is refused
- **AND** the message names the holder

#### Scenario: One broken checkout in a batch
- **WHEN** the lead deletes three workers and one legacy checkout is on a detached HEAD
- **THEN** that worker reports its error
- **AND** the other two are deleted

#### Scenario: A queued check run
- **WHEN** a worker with a queued check run is deleted
- **THEN** its check run is cancelled

