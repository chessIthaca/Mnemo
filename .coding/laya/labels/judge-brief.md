# Judging brief: which model tier a step needs

Each line of your batch file is one JSON object: `case_id`, `text` (a plan step written for an AI coding worker), `source_ref`. For each step, decide the cheapest tier whose worker would most likely finish it correctly in one pass, given the text as written.

## Tiers (cheapest first)

- **trivial**: a rename, a typo, a version bump, a config value, a copy change, a log line, dead-code removal, a doc comment, a single-file mechanical edit, a lookup or check. There's no design and nothing subtle.
- **routine**: work with a complete spec, even across several files. Examples: implement a specified function, add tests for existing code, wire an existing API into a new caller, build a UI component from a spec, add a schema or DTO field, follow an existing pattern, refactor inside one module. The step names the files, contracts and tests, so the worker mainly follows instructions.
- **medium**: a multi-file change where the spec leaves real choices to the worker. Examples: a feature across a few modules, an endpoint with its tests and UI, a migration of call sites, a non-trivial refactor.
- **high**: subtle bugs, races, flaky tests, data loss, performance regressions, security, persistence formats, cross-module or shared-contract changes, concurrency, or design decisions the spec leaves open. Also root-causing a defect not yet understood.

## How to judge

- Judge the work itself, not the length of the text. A long, precise spec for a mechanical change is still routine, or even trivial.
- Spec completeness matters. The same change is routine when the step pins the files, signatures and tests, and medium when it leaves the design open.
- Difficulty signals for high: concurrency or locking, persistence or wire formats, migrations of stored data, security or auth, cross-process protocols, "find out why", flakiness, perf.
- A lead-only step (an end-to-end run, a manual verification, "the lead does X") is judged by the work it describes.
- When torn between two tiers, pick the one you'd bet on, not the safer, more expensive one.

## Output

Write one JSON object per input line, in the same order, to the output file you're given: `{"case_id": "<copied exactly>", "tier": "trivial|routine|medium|high"}`. Use only those four tier words. Don't copy the text, and write nothing else to the file.
