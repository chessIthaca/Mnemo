## ADDED Requirements

### Requirement: A drift check reads current text, in parts
Each spec's model drift check SHALL send the model the spec without its History and Removed Requirements sections, its requirements' History lists and its 'Superseded during plan' lines, together with only the text the plan changed instead of the whole earlier spec; it SHALL split a spec longer than 12,000 characters at its section and requirement headings into parts that it checks at the same time, and every finding SHALL still quote the merged spec verbatim.

**Why:** The model read the whole spec twice, before and after, so a 40 KB spec cost about 80 KB of input per call; long specs ran out of time and each run found a different subset of the contradictions, which cost the lead extra rounds. The History lists and the 'Superseded during plan' lines record old versions on purpose, and 2 of the 20 waived drift findings quoted exactly those lines. Splitting at headings keeps every requirement whole for the model, and checking the parts at the same time keeps the wall time near one part's.

**Decisions:**
- Parts never split a requirement block; a block larger than the limit is a part of its own.
- A failed part fails the spec's check, so the spec is checked again rather than half-checked.

#### Scenario: A long spec is checked in parts
- **WHEN** a plan changes a spec whose current text is longer than 12,000 characters
- **THEN** the drift check sends several model calls at the same time, each with one part of the spec
- **AND** every requirement is in exactly one part

#### Scenario: Recorded old versions are never flagged
- **WHEN** a spec holds a 'Superseded during plan' Decisions line and requirement History lists
- **THEN** no drift prompt contains them

## MODIFIED Requirements

### Requirement: Spec changes are previewed for contradictions when they are written
When plan_create or plan_update records spec deltas or spec edits, the system SHALL check the touched specs for statements the plan's spec changes contradict, with the same check the close-time drift pass runs, as an advisory that refuses nothing and records no finding. Where a lead notice channel is wired, the tool SHALL return without waiting for that check, and the check SHALL deliver its findings, and any spec whose check did not finish, as one lead notice; a check that found nothing SHALL send no notice, and a check superseded by a later one for the same plan SHALL deliver nothing. Without a notice channel the result SHALL list them, with a spec whose check does not finish within 30 seconds named as not checked. The close-time drift pass SHALL still gate the close.

**Why:** The synchronous preview made every spec-carrying plan_create and plan_update wait on the drift model: up to 30 seconds per spec, and on long specs it ran out of time and the close checked again anyway. The FactoryGame lead lost three such waits on one plan, and on Mnemo's own history the drift calls averaged 36 seconds, almost all of it model reasoning. The lead's time and tokens cost far more than the cheap model, so the advisory moves off the lead's path into a notice. Dropping the preview was rejected because it is the cheapest point to fix a contradiction; caching was rejected because each update changes the deltas it checks.

**Decisions:**
- A background preview has nobody waiting, so it gets the close's 90-second limit, not 30 seconds.
- Each preview run has its own notice key: the lead notice loop drops a key it has already delivered.
- Silence means nothing was found; a notice for a clean check would only add noise.

#### Scenario: A contradiction arrives as a notice
- **WHEN** plan_update adds a spec edit that contradicts a sentence in the touched spec, with the lead notice channel wired
- **THEN** the result returns before the check finishes and says the check runs in the background
- **AND** a lead notice lists that sentence under 'Spec drift preview'
- **AND** no spec finding is recorded
- **AND** the close still blocks on it until it is fixed

#### Scenario: A newer preview supersedes an older one
- **WHEN** two plan_updates with spec changes follow each other while the first check is still running
- **THEN** only the second check delivers a notice

#### Scenario: Without a notice channel the result carries the preview
- **WHEN** plan_update adds a contradicting spec edit and no notice channel is wired
- **THEN** the result lists that sentence under 'Spec drift preview'

#### Scenario: No spec changes, no preview
- **WHEN** plan_update records only progress
- **THEN** no drift check runs

