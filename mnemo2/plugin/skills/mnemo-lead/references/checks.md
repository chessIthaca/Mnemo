# Checks, long commands and fresh bases

Read this before you change `.coding/checks.toml`, when `lead_run` refuses a command, or when a worker shows `stale_base` with a hint.

## checks.toml

`.coding/checks.toml` says what the checks are. The tables:

- `commands`: exact command strings, run as written in the checkout root — no chaining, pipes or redirection.
- `[paths]`: command → globs. A worker run or merge train skips a command no changed file matches, a Markdown-only change skips every command except one whose globs claim a changed Markdown path, and a change to `checks.toml` runs everything.
- `[scope]`: command → `"lead"` (the lead check only) or `"on_request"` (only a lead check started with `on_request` true, which you pass only when the human asked). Unlisted commands are worker scope: they run on worker runs, merge trains and the lead check. A worker's own `checks.toml` cannot change this table.
- `[lanes]`: command → a lane name of 1-32 characters from `a-z`, `0-9` and `-`. Commands in different lanes run at the same time, and each non-main lane builds in its own `CARGO_TARGET_DIR`.
- `[regression]`: `command` (with `{name}`) and `ran` (the text proving the test ran); `[regression_js]` takes the same two keys for a vitest test title.
- `[mutation]`: `command`, `missed`, `auto` (default true) and `sweep`.
- `[lead_run]`: `commands` — extra exact commands you may run with `lead_run`, beyond `commands` and every scope.

This repository's own `.coding/checks.toml` is the full example: its comments explain every key.

## Long commands

Run builds and full test runs with `lead_run {command}` instead of the shell. Its live output shows in the Mnemo output pane and the Checks view.

The command must be listed in `.coding/checks.toml` `commands` or `[lead_run] commands`. It must match exactly: no chaining, piping or redirection. If it is missing, add it there. That is a committed change the human sees.

`lead_run` answers at once. It waits its turn on the machine's check line. The result arrives as a notice.

Never use `lead_run` for a command that restarts Mnemo, such as `npm run rebuild:mnemo2`. Run that in the shell. Post a one-line update in chat at its start and its end.

## Fresh bases and other branches

Every worker starts from the lead branch's current tip, and its prompt names that commit. An idle worker with no commits of its own is fast-forwarded to the lead tip before your next message reaches it, and the message says so. A worker that already has commits is never rewritten: `team_status`, `team_check` and `team_merge` report `stale_base`, the number of lead commits its branch lacks. Mnemo's own bookkeeping commits (plans, reviews, knowledge, openspec, laya, the backlog) never count. `team_check` and `team_merge` add a stale-base line only when a missing lead commit changes a file the worker's branch also changes (`stale_overlap` in `team_status` names them), or when Git could not compare the branches; a lead change to other files shows only as the `stale_base` count, because the lead check after the merge covers that combination.

`team_integrate` brings a worker up to date: when a stale-base line names overlapping files (or Git could not compare the branches), or `team_status` shows `stale_base` with a `hint`, and those commits matter (the worker needs code that landed meanwhile, or its checks ran without it), call it with the worker id and the lead branch — the stale line and `team_status`'s `hint` name the exact call. It merges any existing local branch into a worker's branch, in the worker's checkout, so use it too when a step needs another worker's branch. A conflict aborts the merge, changes nothing and lists the files. A Mnemo worker hears about the merge with its next message; for an agent worker, pass on the note in the result. The merge commit is a new tip, so checks and review start over.
