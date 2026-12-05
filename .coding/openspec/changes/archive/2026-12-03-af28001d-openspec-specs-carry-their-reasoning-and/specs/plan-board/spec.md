## ADDED Requirements

### Requirement: Requirements carry their reasoning and revision history
Each requirement in a capability spec SHALL be able to carry a Why block, a Decisions list and a History list between its normative text and its scenarios. When a plan closes, the system SHALL append one History line per change (date, operation, plan id and title, note, link to the archived change), SHALL keep the History of a modified requirement, SHALL move a removed requirement with its reason and History to a Removed Requirements section, and SHALL archive the replaced text of every modified, removed or renamed requirement.

#### Scenario: A modified requirement keeps its history
- **WHEN** a plan with a MODIFIED delta for a requirement that has History closes
- **THEN** the requirement shows the new text and its earlier History lines
- **AND** a new History line names the date, 'modified', the plan and a link to the archive folder
- **AND** the archive folder holds the old requirement block in previous.md

#### Scenario: A removed requirement stays visible
- **WHEN** a plan with a REMOVED delta closes
- **THEN** the requirement is listed under Removed Requirements with its reason, date, plan and History

#### Scenario: Old specs are unchanged
- **WHEN** a spec without Why, Decisions or History blocks is read and rendered without a delta
- **THEN** the rendered file is byte-identical to the input

### Requirement: Spec deltas state why
plan_create and plan_update SHALL refuse an ADDED or MODIFIED requirement whose why is missing or shorter than 40 characters, naming the capability and requirement. plan_update SHALL accept the same no-spec-impact declaration as plan_create for steps it adds.

#### Scenario: A delta without a reason is refused
- **WHEN** plan_create carries an added requirement without why
- **THEN** the plan is refused and the message names the requirement and asks for its reason

#### Scenario: Later steps can declare no impact
- **WHEN** plan_update adds a step touching a governed file and carries spec_impact none with a reason
- **THEN** the step is added

### Requirement: Governed files exist
Every governed_files entry in .coding/openspec/config.yaml SHALL name an existing file or a glob that matches at least one file, enforced by a repository test.

#### Scenario: A dead entry fails the build
- **WHEN** config.yaml lists a file that no longer exists
- **THEN** governed_files_exist_in_the_repo fails and names the capability and path

