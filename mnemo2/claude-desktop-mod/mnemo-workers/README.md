# mnemo-workers (Claude Desktop mod)

A band above the prompt in Claude Desktop's Code tab that lists the running Mnemo2
workers of the session's project with their short model name (`kimi`, `glm`,
`deepseek-f`; `-f` marks a flash model), plus a status entry `Mnemo ▶N ◆M`
(running / other shown: `▶` counts active workers and a running check, `◆` the
other shown workers only). Workers blocked on your approval or
answer stay listed; finished ones (completed, in review, failed) show for two
minutes after their last activity, then leave the band. Clicking a worker's name
opens that worker in Mnemo2's mission control.

A newer Mnemo2 also reports the lead's own work, which the band shows above the
worker rows and which keeps it visible when no worker is shown: the running check
(`▶ Lead check · <command> (n/m) <elapsed>`, `▶ Merge check (<workers>)` or
`▶ Check <id>`, with `· +N queued` while check runs wait) and a `◆ N check run(s)
queued` row when nothing runs yet. When open plans wait on the lead, the band ends
with `◆ N plans waiting` (`◆ 1 plan waiting` for one); that line alone never shows
the band. An older Mnemo2 without `waiting_plans` is counted from its step list.
These rows are plain text, so clicking one does nothing; a summary without `lead`
(an older Mnemo2) behaves exactly as before.

It also adds a docked **Mnemo output** pane: `/mnemo-output` opens it, and it opens
by itself once when a check run starts. The pane shows the live run — the header
(`▶ Lead check · <command> (n/m) · <elapsed>`, `▶ Merge check (<workers>)`,
`▶ Check <id>` or `▶ Lead run · <command> · <elapsed>`), the commands already
finished (`✓` passed, `✗` failed, `~` flaky, `–` skipped, with their durations)
and the run's last output lines dimmed. When nothing runs it shows the newest
finished run (result, command count, duration and how long ago it finished), or
`Nothing is running.`. A lead run (a command the lead ran through Mnemo's
`lead_run` tool) also gets the band row `▶ Lead run · <command> <elapsed>`.

While Mnemo2 is down for a rebuild (`npm run rebuild:mnemo2`), the pane reads
`%USERPROFILE%\.mnemo\logs\rebuild-mnemo2.log` (only when it was written in the
last 30 minutes) and shows `▶ Mnemo rebuild` with the log's last lines, or
`✓ Mnemo rebuild done` / `✗ Mnemo rebuild failed`; while the rebuild runs, the
band shows `▶ Mnemo rebuild · <last log line>`.

It reads `mnemo2-mcp team-summary --json` every 4 s (and after each Mnemo tool call)
and runs `mnemo2-mcp show-worker <id>` on a click. Both are read-only; the helper is
expected at `%USERPROFILE%\.mnemo\bin\mnemo2-mcp.exe`. Outside a registered Mnemo2
project the band stays hidden.

## Install

Mnemo2's Settings → Claude Code → Connect installs this mod together with the
`mnemo` plugin. From a source checkout whose `mnemo` marketplace points at
this repository, run `claude plugin install mnemo-workers@mnemo` once. The
band only appears in a new or restarted Claude Code session. For development,
load the folder as a plugin directory: add it to `CLAUDE_CODE_PLUGIN_DIRS`, or
start Claude Code with `--plugin-dir <path>/mnemo2/claude-desktop-mod/mnemo-workers`.

## Check

```
claude plugin validate mnemo2/claude-desktop-mod/mnemo-workers
claude plugin test mnemo2/claude-desktop-mod/mnemo-workers
```
