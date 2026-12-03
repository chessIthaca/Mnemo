# code-search

## Purpose

## Requirements

### Requirement: Search covers large source files and names what it skips
The search and search_read tools SHALL search every non-ignored file up to the search walk ceiling (16 MB), whatever the code graph's own 1 MB index cap, on both the tree-walk and the index-served path. A file they skip for size MUST be named in the answer, and a glob that matched only such files MUST say so instead of answering that the glob matched no files.

#### Scenario: Token in a file over the index cap
- **WHEN** a source file of 1.2 MB contains a token that no other file contains
- **WHEN** search runs for that token, literal or regex, with or without a glob naming the file
- **THEN** the answer lists that file and the matching line

#### Scenario: Index-served literal query
- **WHEN** the content index serves a literal query
- **WHEN** a source file over the 1 MB index cap contains the literal
- **THEN** the answer still lists the match in that file

#### Scenario: File over the walk ceiling
- **WHEN** a file above the search walk ceiling matches the glob
- **THEN** the answer names it as skipped: "skipped N file(s) over X MB: ..."

#### Scenario: Glob naming only oversize files
- **WHEN** a glob matches only files above the walk ceiling
- **THEN** the answer names those files as over the ceiling and does not say the glob matched no files
