# Changelog

All notable changes to Mnemo are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versioning follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Each release also
gets GitHub release notes; the installers are built by
`.github/workflows/build.yml` when a `v*` tag is pushed (release steps:
`.coding/knowledge/how/2026-11-12-cut-a-mnemo-release-with-the-security-and-depend.md`).

## [Unreleased]

## [2.18.0] — 2027-01-01

Claude Code reads much less when it leads a Mnemo team, every Mnemo tool says what it does to your project, and a new page explains what happens to your data.

### Added

- **Privacy page.** [docs/PRIVACY.md](docs/PRIVACY.md) says in plain words what Mnemo stores, what leaves your computer and how to delete it.
- Every Mnemo tool has a readable title and tells Claude Code whether it only reads and whether it can remove something.

### Changed

- `plan_show` answers are much shorter: about 2,900 instead of 13,300 characters for a typical plan. The last line names the parts left out, and `include`, `step` or `full` returns them.
- The lead guide in the Claude Code plugin loads 20 KB instead of 57 KB. Its rules for special cases moved into six files that Claude Code reads only when it needs them.

### Fixed

- Git now ignores `.coding/tmp/` and `.coding/browser/` in every project Mnemo opens. Task texts for agents, and screenshots taken before a project's first worker started, could end up in a commit when you added all files by hand. Files that are already committed stay in Git.

## [2.17.1] — 2026-12-31

Mnemo answers Claude Code much more briefly when it asks about the team, so a session spends fewer tokens on it.

### Changed

- `team_status` answers are much shorter: about two thirds less text on 1,022 recorded answers. They show what the lead acts on, `more` names the parts left out, and `include` returns exactly those. Check runs of other workers no longer come with a question about one worker.
- The other team tools, such as `team_review` and `team_merge`, answer with the same short worker entry.

### Fixed

- Two Mnemo windows that start at the same moment no longer share a temporary file when they update the `mnemo2-mcp` helper, so one cannot disturb the copy of the other.

## [2.17.0] — 2026-12-31

The Claude Code plugin can be installed straight from GitHub, and Mnemo's proof of a bug fix's regression test gets stuck less often.

### Added

- **Plugin from GitHub.** `claude plugin marketplace add chessIthaca/Mnemo` and then `claude plugin install mnemo@mnemo` install the Claude Code plugin. Claude Code takes the plugin from the Mnemo2 on your computer, so an updated Mnemo2 brings its plugin along without a reinstall. This needs Mnemo2 2.17.0 or newer, started once, on Windows or on macOS on Apple silicon, with the default `~/.mnemo` folder. It does not work in claude.ai chat.
- `mnemo2-mcp plugin-dir` prints the folder of the plugin that the installed Mnemo2 wrote. The GitHub install uses it.

### Changed

- **Settings → Claude Code** recognizes a plugin installed from GitHub, and **Connect Claude Code** leaves that marketplace as it is.
- Developers add the marketplace of a source checkout from its `mnemo2` folder, no longer from the repository root.

### Fixed

- Checks that the lead or a worker recorded are no longer announced to Claude Code as a check run that Mnemo finished.
- Mnemo's proof that a regression test fails without its fix no longer takes normal Rust code for test code because it stands below a `#[cfg(test)]` item. Such a proof could not decide, and the merge was refused.
- Restating a proof finding in a review no longer keeps the merge blocked after you close the finding as `wontfix` with a reason.
- An update of the `mnemo2-mcp` helper is swapped in with one rename, so Claude Code never starts a half-copied helper, and a failed swap keeps the old one.

## [2.16.0] — 2026-12-29

The code graph reads more C# and re-indexes large projects in seconds, and Mnemo's own bookkeeping commit no longer blocks a dispatch or takes files you have staged.

### Changed

- The code graph uses tree-sitter-c-sharp 0.25, which parses more C# files without errors, and it indexes the code in every `#if`, `#elif` and `#else` branch, C# unions, and `a?.B()` calls. Every project is indexed again once after the update.
- Dependencies: typescript 7.1.2 with @sveltejs/ts-content-mapper 0.2.2, fastembed 8.1.2, tokenizers 1.0.1 and tree-sitter-c-sharp 0.25.0.

### Fixed

- Re-indexing a large project after an update now takes seconds instead of many minutes, and code searches no longer wait minutes for it.
- Mnemo's `coding: bookkeeping` commit holds only its own files. A source file you had staged could end up in it when a worker was dispatched.
- A plan, review or knowledge file removed with `git rm` no longer refuses every dispatch and merge.
- A dispatch or merge is no longer refused because one of Mnemo's temporary files disappeared while it was committing its bookkeeping.
- A dispatch no longer concludes an unfinished merge in your checkout. It is refused, with a message that names the merge.

## [2.15.0] — 2026-12-29

A plan now closes only after a full check run on all its merges and the lead's recorded end-to-end verification, and Rust builds on Windows keep their incremental cache while Mnemo watches the code.

### Added

- **Close gates.** A plan closes only after a passing lead check whose tip holds all of its merges (every worker and lead command in `.coding/checks.toml`, none skipped) and, while Claude Code leads, the lead's recorded closing verification. `plan_step_done` takes `closing_verification` (at least 40 characters; `step` is then optional): what the lead exercised end to end and what it saw. A later merge or revert makes either record stale. Research plans, plans that merged only Markdown or nothing, and projects with no lead-check command are exempt. Each refusal names what is missing and the call that supplies it, and the review report ends with a `## Close gates` section.
- Mnemo records every passing lead check on each open plan it covers and closes the finished ones, and starts the lead check itself after the merge that leaves a plan waiting only on it.
- **Diagrams in the README.** "How a task flows" shows the software factory at a glance, the detailed flow, and a table of the eleven gates: who runs each one, and whether a failure goes back to the same worker or a new one.

### Changed

- The Mnemo band in Claude Code lists only running work. Plans waiting on the lead collapse into one "◆ N plans waiting" line (mnemo-workers 0.4.0), and the lead summary reports `waiting_plans`.
- Dependencies: tokio 1.55.0, uuid 1.30.0, similar 3.3.0, thiserror 2.0.24, notify 9.0.1, tree-sitter 0.27.3, libc 0.2.192, tauri-build 2.8.1, svelte 5.63.0, vite 8.4.6, @sveltejs/vite-plugin-svelte 7.4.0, svelte-check 4.8.2, @lucide/svelte 1.96.0, dompurify 3.5.2, highlight.js 11.13.0, markdown-it 15.2.2, jsdom 31.3.0, @tauri-apps/cli 2.13.1, softprops/action-gh-release 3.1.1 and codeql-action 4.39.7.

### Fixed

- On Windows the code-graph watcher no longer opens newly created files. Opening them stopped the Rust compiler from saving its incremental cache, so every build started cold.

## [2.14.0] — 2026-12-18

Long builds and test runs are now visible in Claude Code while they run, and OpenAI reasoning models work in workers.

### Added

- **Mnemo output pane in Claude Code.** The mnemo-workers mod (0.3.0) opens a docked pane when a check run or a `lead_run` starts. It shows the running command with its live output, the commands already finished, and the last result. `/mnemo-output` opens it by hand. During `npm run rebuild:mnemo2` it shows the rebuild's log.
- **`lead_run` tool.** The lead runs one long command through Mnemo instead of the shell, so its output shows in the pane and the Checks view. Only commands listed in `.coding/checks.toml` (`commands` or the new `[lead_run]` table) run. A hint suggests it when a lead starts a long build or test command in the shell.
- **The lead's own work in the Mnemo band.** The band above the prompt shows the running lead check, the queue, and plan steps that wait on the lead.
- **OpenAI Responses API.** An endpoint or a single model can be set to use it on the Endpoints page, so OpenAI reasoning models can use tools and a reasoning effort together in workers.
- **Plan prose from a file.** `plan_create` and `plan_update` take `from_file`, a Markdown draft under `.coding/tmp/plan-drafts`.
- `npm run rebuild:mnemo2` writes its output to `~/.mnemo/logs/rebuild-mnemo2.log`.

### Changed

- The spec drift preview runs in the background and arrives as a notice, so `plan_create` and `plan_update` no longer wait for it. Long specs are checked in parts.
- A check that fails on a broken Rust incremental cache cleans the workspace's crates and runs once more. `[heal] incremental_cache` in `.coding/checks.toml` turns this off.
- Dependencies: rusqlite 0.44, serde 1.0.230, serde_json 1.0.157, getrandom 0.4.4, fastembed 7.8.2, chrono 0.4.46, vite 8.4.2, jsdom 31.2.0, @lucide/svelte 1.90.0 and codeql-action 4.39.6.

### Fixed

- When an OpenAI model refuses tools together with a reasoning effort, the retry now turns reasoning off explicitly instead of failing the same way again.
- A revised requirement sent as `added` is accepted when the same plan already added it.
- Claude Code agent workers launched without worktree isolation are found and registered on their own.
- The waiter no longer tells the lead to merge a worker that is already merged.

### Security

- The remote link's 32-byte keys use full operating-system randomness, and key-storage warnings no longer print the keychain account name or the keys file path.

## [2.13.0] — 2026-12-09

OS keychain storage for endpoint API keys, lead checks that close plans, and pool checkouts left behind after a crash that are now reclaimed.

### Added

- **OS keychain storage for endpoint API keys.** An optional switch on the Safety page keeps API keys in Windows Credential Manager or the macOS Keychain. The keys file then holds `keychain:<endpoint>` references instead of the keys themselves.
- **Lead checks close plans.** A passing lead check whose tip holds every merge of a plan ticks the plan's Integration check step and closes the plan. Mnemo starts that check itself after the merge that leaves it as the only undone step.
- **New lead tools.** `team_delete` removes a finished worker (`plan_abandon` now points to it), and `history_query` runs read-only SQL over Mnemo's own event history.
- **Knowledge records name their sources** and the commit they were written at. Memory health flags a record whose sources are gone or whose cited files have changed since.
- **Spec contradiction preview.** `plan_create` and `plan_update` show spec contradictions before a plan is written.
- Routine-tier workers can use `session_search`.

### Changed

- tauri 2.13 (tauri-plugin-dialog 2.9, tauri-build 2.8, @tauri-apps/api and cli 2.13) on a re-vendored wry 0.58.2 that keeps the Browser pane's OS-account single sign-on and hard-reload patches.
- The stale-base warning shows only when the lead changed a file the worker also changes, or Git could not compare the branches. Mnemo's own bookkeeping commits no longer count.
- Lead checks rerun a failing test once. A test that passes on the rerun is recorded as a flake with a backlog item, and failing tests are named at the top of the notice.
- Merge notices lead with the board outcome. A follow-up audit continues the first audit's agent and reviews only the delta.
- The spec drift pass at plan close runs in parallel, at low effort, with a time limit, and reuses its results per spec. The `plan_create` recall rider is trimmed to 3 typed hits.
- Dependencies: serde_json 1.0.155, which 8.0.7, sha2 0.11.3, windows-sys 0.101, svelte 5.60.2, vite 8.4.1, dompurify 3.5.1, @lucide/svelte 1.88.0, the Inter and Source Serif 4 fonts, actions/setup-node 7.2.0 and softprops/action-gh-release 3.0.5.

### Fixed

- Pool checkouts left on a merged worker's branch with no worker record (for example after a crash) are reclaimed and reused instead of piling up. A pool that holds uncommitted work is named to the lead instead.
- Durability after a hard reset: the team ledger syncs before it replaces `team.json` and keeps the previous ledger as a backup, and every replace-writer syncs its temp file before the rename and the directory after it.
- The regression proof counts a failing run as red only if the test actually ran; a build failure is reported as inconclusive.

## [2.12.0] — 2026-12-06

lead round trips, held plan drafts and Endpoints context warnings, plus leaner lead tool replies.

### Added

- **Lead round trips.** `mnemo2-mcp wait --follow` streams notices under Claude Code's Monitor tool, so the lead sees worker notices as they arrive. `team_merge` and `team_route_fix` queue behind a running check run or regression proof instead of refusing. A launched Claude Code agent registers itself, so `team_agent_started` is no longer needed. A stale base reports `team_integrate` by name, and workers are told to ask for it.
- **plan_create.** A refused plan is held as a draft, and the retry takes its `draft_id`. All gates refuse in one answer, recall runs on the refusal, and `spec_owners` lists the specs that govern a plan's files.
- **Endpoints settings.** A warning shows when a model has no context size set, a context size of 0 is refused, and a cached-read price column sits beside the input and output prices.

### Changed

- Lead tool replies are short: agent prompts go to files, and `team_status` has an `include` option. The lead instructions and skills carry the lean lead habits.
- Mnemo commits `.coding` bookkeeping itself at dispatch and merge.
- `team_resume` keeps a Mnemo-run worker on its Mnemo model; handing it to a Claude Code agent takes `claude_agent: true`.
- Workers batch their edits and reads: the worker prompt says so, and a same-file edit nudge points it out.
- Tests: the load-timing race tests and the real-git review-gate merge tests run only on request.

## [2.11.0] — 2026-12-05

ergo support: ergo on Ollama now reuses its prompt cache, plus OpenSpec specs that carry their history, faster and safer check runs, and Claude Code agent workers that are easier to follow.

### Added

- **ergo support.** Mnemo now lays out each request for the model's prompt-cache rule. ergo on Ollama reuses its cache only when a request starts with the whole previous request. Workflow notes it has already sent stay where they were sent, and changed notes are added at the end instead of moving. In a live run, ergo cached 93.9% of its prompt tokens; before, it cached almost none. DeepSeek and every other model keep their current layout. ergo's cached-token price is now listed in the tiers config.
- `scripts/probe-ollama-cache.mjs` tests whether an Ollama model reuses its cache: synthetic repeats, cache lifetime, and replays of real captured requests. It never prints your API key.
- OpenSpec specs carry each requirement's Why, Decisions and History. A plan can edit a spec's Purpose and other sections. A lint at planning time flags files claimed by two capabilities, and the merge gate notices behaviour changes that no spec covers. The backfill report counts only plans closed after the spec was first committed.
- New capability specs: lead-session, llm-providers, command-safety and memory-search. code-search now governs its files.
- Merge trains: several reviewed workers are checked together in one run. A train only groups workers that use the same check commands, and its members are told when it stops.
- A Checks view in Mission Control shows the running check run, the queue, merge trains and recent results.
- Queued and running check runs survive a Mnemo restart. `team_stop` drops a worker's own runs, and the lead's checks run on a fixed snapshot of the branch tip.
- Background mutation sweep: after every merge, Mnemo2 runs `cargo mutants` on the merged change as a low-priority background job. The job yields to check runs and survives restarts. For each merge, it files one "likely untested" backlog item for the lines the nearby tests don't catch. It's off unless `.coding/checks.toml` `[mutation]` has a `sweep` command, and the `auto` switch makes it run only on request.
- Claude Code agent workers show their real time, tokens and cost, and their screenshots in the worker chat. A worker the lead resumes after its turn ended is followed again. Agent workers can use Mnemo's read tools.
- Old finished workers can be deleted, while workers with unmerged work are kept. The Project page has a setting for how many finished sessions to keep.
- Configured output caps above 32K tokens are honored.

### Changed

- The lead picks every worker's tier. `tier: "auto"` uses a hint learned from past finished steps (a kNN vote over the finished routing log), or else the fallback tier. A cleared hint never overrides an explicit tier and shows as one `Routing hint:` line. Settings → Tiers shows the Routing hint block. Every dispatch, outcome and reroute is logged in every routing mode, so the hint keeps learning even when hints are hidden.
- A documentation-only worker change skips the full checks, but a Markdown file that a check's `[paths]` claims still runs that check.
- All git access goes through one internal layer, so tests run against a fake git and real-git tests form their own gated tier.
- Dependencies: cookie 0.18.3 (security fix), notify 9 and async-tungstenite 0.35, minor and patch updates for anyhow, clap, fastembed, zip, svelte, vite, vitest, dompurify and @lucide/svelte, and CodeQL actions 4.39.5.

### Fixed

- A check run can no longer move the checkout: git in the test temp folder is isolated and HEAD is guarded. A run first in line shows as running, and the flaky-test rerun reads the full test output.
- The Mnemo tools stay available after a failed MCP start.
- A Claude Code audit stays read-only, and its launch approval is tied to its claim. A Claude Code agent worker finishes on its hand-back, and a relaunch after a refused launch gets a pool checkout.
- Notices for a lead that went idle are held until it re-attaches.
- `openspec validate` runs on Windows.
- Worker-host reconciling retries and backs off, and it never releases a live remote worker's checkout.
- Settings: the default lead model can be set from the UI. Specs opens with the saved config, and Safety shows "Saved".

### Removed

- The Laya classifier and everything it drove: the downloaded `laya-serve` sidecar, the managed-runtime install and the hosted Jev mode, the classifier settings and its check, memory auto-typing, tool-choice steering, failure triage with its kNN overlay, kernel per-turn routing and the dispatch drift nudge. On start Mnemo deletes the old download, its training logs and `~/.mnemo/run/laya`, keeping `laya/training/dispatch_routing.jsonl` and `laya/training/learnings_imports.json`. Old `[general.laya]` and `[general.routing]` config tables are ignored on load and dropped on the next save.

## [2.10.0] — 2026-11-26

Worker hosts, so Mnemo workers (and Claude Code workers) run on a second Windows or Mac computer.

### Added
- Worker hosts: pair another Windows or Mac computer with `mnemo2-node` and the hub places workers there, so their builds and checks run on that machine. Code travels as git bundles, model calls and shared memory stay on the hub, and the host needs no API keys.
- **Settings → Worker hosts**: pair a host with a one-time code, link it to an SSH connection, unlink and revoke. Each host shows its operating system, connection state, check result and busy slots.
- Claude Code workers on a linked host: the lead starts the session over the desktop app's SSH connection to the host. Linking a host is your approval, and Mnemo never launches `claude` itself.
- Every worker shows its host: a badge such as `studio` in the worker list and `host: studio` in its detail, with an away state and time while the host is unreachable.
- When a host goes away, Mnemo workers continue if it returns within the outage budget, Claude Code sessions keep working, and `team_resume` continues workers after a failure or a host restart.
- A host keeps one to eight warm checkouts per project (`--slots`, default 2).
- The `mnemo2-node` binary ships in the Windows installer and the Mac app bundle, and `docs/WORKER-HOSTS.md` walks through installing and pairing a host.

### Changed
- Git-heavy hub-to-host calls (bundle upload, checkout and fetch) wait up to 180 seconds, so a large repository or a busy host no longer fails with a timeout.
- A merged worker's checkout on its host is released automatically, a reused dispatch names the host's live SSH connection, and a finished worker drops its away state.
- Development check runs bind only loopback, so they raise no firewall prompt.

### Fixed
- A host trims only idle checkouts and never one a worker is still using.

## [2.9.0] — 2026-11-25

Claude Code agent workers start without a permission prompt and are handed back more patiently, and Mnemo2 shuts down cleanly.

### Added
- A Claude Code agent worker's launch is approved without a permission prompt: Mnemo puts a one-time token on the first line of each launch prompt it hands the lead, and the gate approves only a launch carrying a live token, once. It covers worker launches and records only, and a launch without the token falls back to Claude Code's own rules.
- An explicit code-embedder option for the engine: automatic is the default, and off never builds or downloads the code model.

### Changed
- An agent worker goes back to Mnemo's models only after its Claude Code lead has been away for a grace period (`[routing] agent_hand_back_minutes`, default 30, 0 hands back at once), and Mnemo looks for the agent before handing an unlaunched worker back.
- A non-isolated agent launch while a worker waits for its agent is denied with a reason that says how to relaunch it.
- Test temp folders stay inside the checkout's `target` folder instead of the system temp folder, and killed test command trees are reaped so folders stop leaking.
- Dependencies: svelte 5.59.1 (#154).

### Fixed
- Shutdown waits for aborted tasks and the last engine handle, and releases the memory store and the code graph.
- Memory consolidations finish detached and fit within the app's shutdown deadline.
- In-memory store readers take no shared-cache table locks, so a background write no longer fails with a "table is locked" error.
- A full test run no longer downloads the code model into a temp folder.

## [2.8.0] — 2026-11-23

A tier can run as a Claude Code agent, code search finds code by meaning, and one shared model host serves every window.

2.7.0's installers were never published, so 2.8.0 is the first release after 2.6.0 and carries 2.7.0's changes too.

### Added
- A tier can run as a Claude Code agent: **Run as** on the Tiers page picks Mnemo's own model or a Claude Code agent (Opus, Sonnet, Haiku, Fable) with its own effort, and a step that lands on such a tier is handed to that agent instead of a Mnemo worker.
- Claude Code agent workers are registered, watched and heard from: Mission Control shows an agent's phase, log, activity and its real model, the workers band names its agent, and `team_message`, `team_route_fix` and `team_integrate` reach it.
- Up to three isolated agent workers work at once, spawned one at a time, each in a pool checkout that its shell already starts in; its screenshots survive the checkout's release.
- `find_code` searches code by meaning: describe what a function does and it blends the code model's vectors over every stored symbol (signature and doc text included) with the keyword index and a name match.
- `team_run_checks` runs the whole check battery for the team while a fix round verifies narrowly, and workers record their lead base, follow the lead while idle and report a stale one.
- `team_tiers` reads and changes the tiers, with a warning when a change reaches running work and when a dispatch bypasses a guardrail.
- One `mnemo-models` host per machine serves the embeddings over loopback to every window, under an unguessable token; **Settings → Machine** and **Settings → Models** show its status and what each model is for.
- A changed memory model re-embeds the store automatically, resumes only the rows still stale, and the status line shows the run.

### Changed
- `job` replaces `job_start`: one tool starts a long command and can wait for its result, and `job_wait`, `job_tail` and `job_kill` drive it from there.
- A window's tool calls say what the call is for instead of "Using Bash", built from the arguments as they stream in, and `job` calls read like shell calls.
- Used audits show as done in Mission Control, a finished audit no longer counts as waiting on you, and a stop closes the audit and refreshes the board.
- A model that hit its usage limit is skipped until it resets, and the limit holds through an escalation, a resume and a refusal.
- An agent's `git stash` is refused: the stack is shared with other workers, so park work in a WIP commit instead.
- Free pool checkouts above the worker slot count are trimmed as a soft cap, and an idle one is removed in the background.
- A bug plan records its regression test by the bare test name.
- Dependency updates: rusqlite 0.43, tree-sitter-c-sharp 0.24, clap 4.6, svelte 5.59, vitest 5.1, the Tauri CLI and API 2.12, and the CodeQL actions (#146–#151).

### Fixed
- An npm check in a checkout that never installed its dependencies installs them first instead of failing.
- `run_checks` reports failing tests above git CRLF warnings in a FAIL block.
- A check run no longer fails on the lead's own `.coding/` bookkeeping change, and the lead's tool list refreshes when the tiers change or Mnemo2 restarts.
- Agent workers survive a restart, a short run finishes, a merged one has nothing left to continue, and prompts, notices and refusals suit a Claude agent.
- A dropped regression proof kills and reaps its `git apply` before restoring the tree.

## [2.7.0] — 2026-11-19

Workers run long builds in one call, edit more reliably, prove their tests, and several Mnemo2 windows share one machine.

### Added
- Background jobs: `job_start` runs a build or test as a session-owned job, `job_wait` waits server-side for its exit or a matching line, `job_tail` shows progress and `job_kill` stops the whole process tree. Nothing a job starts outlives its session.
- `run_checks` runs every `.coding/checks.toml` command in one call, reports pass or fail per check with the first errors and failing tests, and records the passing runs as merge checks.
- Mnemo2 proves a bug fix's regression test fails without the fix, and for high-risk work runs a mutation check that reports changed code no test catches as findings.
- Recurring review findings become proposals to enforce them, and the Quality tab shows how merged work holds up per tier and model, plus edit attempts and failures by cause.
- Several Mnemo2 windows share one machine:
  - one Laya server for all of them, ended by a watchdog once no window uses it;
  - a machine-wide limit on heavy builds and tests (Settings → Machine);
  - a per-endpoint "Max requests at once" limit and a shared pause after a rate-limit error;
  - an automatic shared Rust build cache when sccache is installed;
  - an overview of every running window in Mission Control;
  - HOW and DECISION notes in `~/.mnemo/knowledge` that every project finds.
- Hand edits of `~/.mnemo/*.toml` reach every running window without a restart.
- Workers check visual changes with the image tools, and Settings → Models warns when the vision model cannot be used.

### Changed
- A shell command is killed after 20 minutes without output or 60 minutes in total, instead of after a fixed 5 minutes, and a killed command keeps the end of its output.
- Memory search finds records by meaning, not only those whose words match.
- Read receipts follow a worker's own earlier edits, a near-miss edit returns the current text with a fresh receipt, and misshapen tool arguments are repaired or explained with an example call.
- Stale-read redirects no longer count toward the escalation nudge.

### Fixed
- `review_fix` matches line endings like the worker edit tool.
- A missing mutation tool is reported once as a notice instead of as a worker error.
- The memory index updates live when `.coding/` files change, and a leading UTF-8 BOM no longer breaks the record parsers.
- Frontend tests pass on a fresh install again (jsdom pinned to 31.0.0).

## [2.6.0] — 2026-11-16

Workers build faster, and the lead stops running every test suite twice.

### Added
- Workers and audits reuse checkout folders (`.worktrees/pool-<n>`), so their build caches stay warm and a new worker's builds are incremental instead of starting from scratch.
- A worker's own passing runs of the commands listed in `.coding/checks.toml`, run exactly as written in its checkout on the code it then commits, count as merge checks; the lead no longer reruns them.
- **Settings → Claude Code → Connect** also installs `mnemo-workers`, the band that lists the running workers above the prompt in Claude Desktop.

### Changed
- Shell results show stderr before stdout, so an error stays visible when a long output is shortened.
- The worker check list and CI drop the `-p mnemo-app --features mnemo2` runs that only repeated the workspace runs.
- Dependency updates: rusqlite 0.42, fastembed 7.7, vite 8.3.8 and smaller patch releases.

### Fixed
- An audit that has not reported yet can switch its model from mission control.
- `plan_read` with an unknown capability names the real ones and points the worker back to its plan.
- An audit that ends with its findings as plain text still delivers them as its report and frees its worker slot.

## [2.5.0] — 2026-11-15

Mnemo2 keeps itself up to date. Installs of 2.4.0 or older need this release once by hand; from 2.5.0 on, updates arrive on their own.

### Added
- Mnemo2 updates itself: it checks for a new release at start and every 6 hours, downloads it in the background and installs it when you click **Restart now**. Releases publish signed update files and `latest.json`. (#133)

## [2.4.0] — 2026-11-15

Claude Code is ready to lead straight from the installers.

### Added
- The installers ship the Claude Code plugin's `mnemo2-mcp` helper. Mnemo2 installs the plugin and helper into `~/.mnemo/claude-plugin` at every start, and **Settings → Claude Code → Connect Claude Code** registers the plugin with Claude Code in one click, so leading with Claude Code no longer needs a source build. (#131)

### Changed
- The README Quickstart explains how to lead Mnemo2 from Claude Code (#130).

## [2.3.1] — 2026-11-14

The documentation describes Mnemo2 only, plus two fixes.

### Changed

- The README, `docs/FEATURES.md`, `docs/CONFIGURATION.md`, `docs/REVIEW-POLICY.md` and `mnemo2/README.md` describe Mnemo2 only; the README adds install-from-release and first-run steps (#127).
- The README's first-run steps cover choosing the semantic-search model and the optional Laya install.
- `agent.md`: the repository's test and review rules now reach Mnemo2's lead and workers, and the landing rules name the current `main` rulesets (#127).

### Fixed

- Removing an endpoint's model that is the configured default no longer fails: the default moves to the endpoint's next model (#126).
- When Claude Code leads, `search` and `search_read` record stale-index repairs in `index-staleness.jsonl` (#128).

## [2.3.0] — 2026-11-12

Mnemo2 is now the only Mnemo app. Mnemo1, the original desktop app, is retired: its code is gone and its installers no longer ship.

### Added
- Slash commands in Mnemo2's lead composer: `/new`, `/clear`, `/compact`, `/model`, `/stop` and `/help` (#120).
- The last Mnemo1 app features Mnemo2 still lacked (#117).
- Every pull request now runs the build, clippy and the tests (#118).

### Changed
- The Rust toolchain is pinned to 1.99.1 in `rust-toolchain.toml` (#119).
- Settings → Tiers only sets how Mnemo2 picks a worker's tier; the Mnemo1 routing switch, the Reflex option and the mismatch warning are gone (#122).
- Dependency updates, among them rusqlite 0.41, tree-sitter-php 0.25, jsdom 31 and the CodeQL actions (#108–#113, #116, #117).

### Removed
- Mnemo1: the `frontend/` app, its Tauri binary, `start.bat`, `build.bat` and its installers (#120).
- About 5,500 lines of Mnemo1-only core code and dead settings; retired keys in an existing `config.toml` are ignored (#121).

### Fixed
- Mnemo2 workers are no longer moved to another model mid-plan by the per-step reflex lane (#122).
- A flaky model-switch test (#122).
- Backlog items that Mnemo1's Run-All left "With the lead" are closed (#123).

## [1.3.0] — 2026-09-29

The GitHub-reporting sweep: every open Dependabot alert and CodeQL
code-scanning finding was closed, and the dependency set modernized across the
board. Full snapshot with per-finding detail:
`.coding/analysis/2026-09-29-github-security-defects.md`.

### Changed
- **Dependencies modernized** (PRs #16–#60): React 19, TypeScript 7.0,
  Tailwind CSS 4.3 (`@tailwindcss/postcss` replaces `autoprefixer` — 62 files
  migrated with the official upgrade tool), Vite 8, vitest 5, zustand 5,
  react-markdown 10, lucide-react 1.48, chromiumoxide 0.9 (off the removed
  `HeadlessMode`), rusqlite 0.40, tiktoken-rs 0.12, sha2 0.11, toml 1.1, zip 8,
  windows-sys 0.61, directories 6, plus the GitHub Actions bumps (checkout 7,
  setup-node 7, upload-artifact 7, download-artifact 8, action-gh-release 3).
- The vendored tauri pins (`tao`, `wry`, `tauri-runtime-wry`) stayed on their
  `[patch.crates-io]` path overrides through every bump — `Cargo.lock` carries
  no `[[patch.unused]]` entries.

### Fixed
- **React #185 render loop at startup** — zustand 5 dropped the
  `useSyncExternalStoreWithSelector` wrapper; the store now builds with
  `createWithEqualityFn` from `zustand/traditional` (#58).
- The nested-button DOM error in the context popup and the
  uncontrolled→controlled Radix Tabs warning (#60).

### Security
- Closed all 13 open CodeQL findings (#31): workflow token permissions, a
  `Math.random()`-derived React key, two ReDoS-prone regexes (the heuristic one
  validated by a 310,000-command differential fuzz plus a timing table), four
  cleartext-logging test assertions, and the production fix that stops
  `consolidation.rs` logging the session id. Three `rust/insecure-cookie`
  findings were dismissed as false positives (the vendored wry propagates
  `Secure`). The open Dependabot alert (`glib`, GHSA-wrw7-89jp-8q8g) was
  dismissed as unreachable — a Linux/GTK-only lock entry never compiled for the
  Windows/macOS targets.
- Every GitHub Action ref is pinned to a full commit SHA — the one documented
  exception is `dtolnay/rust-toolchain@stable`, which selects its toolchain by
  ref — guarded by `workflows_pin_actions_to_full_shas` in
  `tests/integration/ci_workflow.rs`;
  the build workflows scope `GITHUB_TOKEN` to `contents: read` while the
  release job keeps its `contents: write` override (#41, plus the same-day
  repo-hygiene merge).
- CodeQL runs in **advanced setup** (`.github/workflows/codeql.yml`, weekly,
  `vendor/**` excluded); `.github/dependabot.yml` adds grouped weekly updates
  (the vendored `tao`/`wry` are ignored by design) and `SECURITY.md` documents
  the policy.

### Added
- `.coding/knowledge/how/…-read-the-running-app-webview-console-via-cdp.md` —
  how to attach to the running WebView2 over Chrome DevTools Protocol (the
  technique that diagnosed the #185 loop) (#59).

## [1.2.0] — 2026-09-27

Agentic harness release with Anthropic and Laya model support — **published
without installers**: the tag build's macOS runner hit the 10 s `shutdown_agent`
window (`state_override_survives_429_fallback`), the `release` job was skipped,
and the GitHub release went out with no assets. The window was widened to 30 s
(`4b0764a`) and the failed jobs re-run. **1.3.0 supersedes this release.**

## Earlier

`v0.1.1` (2026-09-21) and `WindowsRelease` (2026-09-13) — see the GitHub
releases page.

[1.3.0]: https://github.com/chessIthaca/Mnemo/releases/tag/v1.3.0
[1.2.0]: https://github.com/chessIthaca/Mnemo/releases/tag/v1.2.0
