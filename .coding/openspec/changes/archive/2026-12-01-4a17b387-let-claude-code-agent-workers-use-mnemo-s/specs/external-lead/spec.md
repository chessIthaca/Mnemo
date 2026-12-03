## ADDED Requirements

### Requirement: Read tools never take the lead's notices
Mnemo2 SHALL NOT drain or append the external lead's queued notices on memory_search, search, search_read or the graph tools, and a memory_search that names a worker_id SHALL NOT count as the lead's recall.

#### Scenario: Agent reads while a notice waits
- **WHEN** a notice is queued for the external lead
- **WHEN** an agent calls memory_search
- **THEN** the answer carries no notice
- **AND** the lead's next team tool call or waiter delivers it

