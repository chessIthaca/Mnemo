## ADDED Requirements

### Requirement: The lead guide loads short and names its parts
The lead skill SHALL load at most 20,000 bytes and SHALL name, at the place where it is needed, each part that holds the full rules for a special case. Every named part SHALL be shipped with the plugin. Rules that protect the user or the work MUST be in the skill itself and not only in a part.

**Why:** The lead skill had grown to 57 KB and was loaded whole at every start and again after every compaction, most of it about cases a session never meets, such as worker hosts. Rejected: cutting rules, because each was added after a real failure, and one skill per topic, because every skill's description is loaded in every session and a lead would have to guess which one applies.

**Decisions:**
- The full text moves word for word into reference files beside the skill, read on demand.
- The headings stay in the skill, so the other skills can go on naming them.

#### Scenario: A lead starts
- **WHEN** Claude Code loads the lead skill
- **THEN** it reads at most 20,000 bytes
- **AND** each part it names exists in the installed plugin folder

#### Scenario: An agent tier
- **WHEN** an answer carries a claude_agent block
- **THEN** the skill names the part to read before launching the agent

