# code-search

## Purpose

## Requirements

### Requirement: Search covers large source files and names what it skips
The search and search_read tools SHALL search every non-ignored file up to the search walk ceiling (16 MB), whatever the code graph's own 1 MB index cap, on both the tree-walk and the index-served path. A file they skip for size MUST be named in the answer, and a glob that matched only such files MUST say so instead of answering that the glob matched no files.

**Why:** The lead rule is that every Claude session and worker searches with Mnemo's `search` rather than grep, so a silent miss breaks the rule it exists to enforce: a search that skipped `src-tauri/src/mnemo2/team/tests.rs` (29k lines, the repo's largest test file) sent agents back to git grep, and three duplicate HOW records already told them to. The code graph's 1 MB per-file index cap is a cost bound for indexing, not a search rule, so plan f62b8b5b raised the search walk to 16 MB on both the tree-walk and the index-served path and made every file a search skips by size name itself in the answer.

**Decisions:**
- The graph indexer keeps its 1 MB per-file cap and only the search walk was raised to 16 MB (plan f62b8b5b).

**History:**
- 2026-12-03 · added · plan f62b8b5b "search/search_read silently skip source files over 1 MB" · The search and search_read tools SHALL search every non-ignored file up to the search walk ceiling (16 MB), whatever… · [change](../../changes/archive/2026-12-03-f62b8b5b-search-search-read-silently-skip-source-f/)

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

### Requirement: A pattern is a regex, or verbatim with literal, and a glob narrows the walk
The `search` and `search_read` tools SHALL match `pattern` as a regular expression by default and as verbatim text when `literal` is true, SHALL limit the searched files to those matching the optional `glob`, and MUST still answer with matches when the pattern is not a valid regular expression, saying that it was matched literally instead of failing the call. A literal-mode search whose pattern contains regex metacharacters MUST say that `literal:false` would match it as a regex, and a glob that matched no file MUST tell the caller to use an extension-anchored shape.

**Why:** Escaping is the failure agents hit most: a pattern such as `(?<` or `a(1)` is either a broken regex or a capture group, and before the literal switch the only way to search for such text was to escape it by hand or fall back to a shell. A broken regex must degrade to a literal match with a note rather than fail the whole call, because the caller asked a content question and the text is searchable either way. The glob is what keeps a common word like `fn` from walking the whole tree.

**History:**
- 2026-12-03 · added · backfilled from the code and memory

#### Scenario: Literal text with regex metacharacters
- **WHEN** a search runs with `literal: true` for text that contains regex metacharacters
- **THEN** the answer lists only lines containing that text verbatim
- **AND** an empty literal-mode answer hints that `literal:false` would match it as a regex

#### Scenario: A broken regex still answers
- **WHEN** a search runs in regex mode with a pattern that is not a valid regular expression
- **THEN** the answer says the pattern was matched literally with a note
- **AND** it lists the lines the text occurs on

#### Scenario: A glob limits which files are searched
- **WHEN** a search carries `glob: "**/*.rs"`
- **THEN** only files matching that glob are searched
- **AND** the answer's header reports how many files were searched
- **AND** a glob that matched no file says so and suggests an extension-anchored shape

### Requirement: A capped result page says more matches exist
`search` SHALL return at most 100 matches per answer, SHALL say when that page was capped and advise a narrower pattern or a glob filter, and MUST report the match and file counts, the number of files searched, the skipped ignored directories and the engine that answered (tree walk or content index).

**Why:** Tool output is charged against the context window, so the page has to be bounded; an unbounded result on a common token would spend the turn's budget on one call. But a capped list read as complete is worse than a short one: without the hedge an agent concludes the code holds only 100 matches and stops looking. The header exists so a miss can be attributed — to the pattern, to the glob, or to the part of the tree the walk pruned.

**History:**
- 2026-12-03 · added · backfilled from the code and memory

#### Scenario: More matches than one page
- **WHEN** a pattern matches more than 100 lines
- **THEN** the answer lists at most 100 matches
- **AND** it ends with a line saying more matches exist and to narrow the pattern or use a glob filter

#### Scenario: A page that fits
- **WHEN** a pattern matches fewer than 100 lines
- **THEN** the answer carries no "more matches" line

### Requirement: search_read reads the files its matches land in
`search_read` SHALL run the same content search and then read the matching files in the same answer, reading at most five files while the `max_files` argument may lower that limit but never raise it, each read from a window around its first matching line with line numbers and per-file size and line caps, and an answer cut by the total size cap MUST say that it was truncated.

**Why:** The ordinary loop was search, read the hit lines, then `read_files` — three calls for one question, and the second call usually wanted only the line numbers the first one already had. Collapsing it into one call is only safe if the read is bounded: a broad search can match dozens of files, and reading them all would blow the context window, so the top five are read in windows that start at their first match instead of at line 1.

**History:**
- 2026-12-03 · added · backfilled from the code and memory

#### Scenario: One call answers the question
- **WHEN** a pattern matches in three files
- **THEN** the answer lists the matches
- **AND** it reads all three files with line numbers in the same answer

#### Scenario: Only a handful of files are read
- **WHEN** a pattern matches in twelve files
- **THEN** at most five of them are read
- **AND** `max_files` can ask for fewer, never for more

#### Scenario: A big matched file is read from its first match
- **WHEN** a matched file is above the content index's 1 MB cap
- **THEN** the read starts at a window around the file's first matching line, not at line 1

#### Scenario: An oversized answer says it was cut
- **WHEN** the combined output passes the total byte cap
- **THEN** the answer ends by saying it was truncated
