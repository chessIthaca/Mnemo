## ADDED Requirements

### Requirement: A stuck shared build cache server is restarted only through sccache
The system SHALL stop the shared sccache server only while healing a broken incremental build cache, only when sccache is that command's rustc wrapper and one of the server's rustc children has run for more than 30 minutes, and only through `sccache --stop-server`; it SHALL then start a new server detached from every command tree, and it SHALL never kill a process by name.

**Why:** One sccache server serves every project, worktree and parallel check run on the machine, so stopping a healthy one fails other builds in flight. A server whose rustc children hung for hours holding file handles is what leaves the incremental cache broken, and the clean cannot succeed while it holds the files. Starting the new server detached keeps the rule that the shared cache outlives the command that used it.

**Decisions:**
- The stuck server is stopped before the clean, because it holds the broken files.

#### Scenario: A stuck server is restarted
- **WHEN** a heal runs while the sccache server has had a rustc child for more than 30 minutes
- **THEN** sccache --stop-server runs before the clean and a new detached server is started

#### Scenario: A healthy server is left alone
- **WHEN** a heal runs while the server's rustc children are younger than 30 minutes
- **THEN** the server is not stopped

