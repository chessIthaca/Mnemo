# Mnemo — configuration reference

How to configure Mnemo2: the global files in `~/.mnemo/` (or `$MNEMO_HOME`), endpoints, models and tiers, MCP servers, and the per-project state. The app is described in [mnemo2/README.md](../mnemo2/README.md), the engine features in [FEATURES.md](./FEATURES.md), the quickstart in the [README](../README.md).

## Files at a glance

| File | What it holds |
| --- | --- |
| `config.toml` | shared settings: safety mode, where API keys are stored (`[general] key_storage`), `[memory]`, `[context]`, `[general.optimizer]`, `[general.machine]`, `[shell_filter]`, `[claude_lead]` |
| `endpoints.toml` | endpoints, their models and pricing, and the five tiers |
| `keys.toml` | API keys (or `keychain:<endpoint>` references, see [keys.toml](#keystoml)) and OAuth tokens, user-only permissions |
| `mcp.toml` | MCP servers |
| `projects.toml` | registered projects |
| `mnemo2.toml` | Mnemo2-only settings: `[routing]` and `[window]` |
| `state-owner-id` | this machine's id, which stamps each project's `.coding/mnemo2/` |
| `bin/mnemo2-mcp` | the Claude Code plugin's helper; Mnemo2 installs it at every start (a source build installs it too) |
| `claude-plugin/` | the Claude Code plugin as a local marketplace (`.claude-plugin/marketplace.json` plus `plugin/` with the helper in `plugin/bin/`), rewritten at every start; Settings → Claude Code connects it |
| `run/` | one `mnemo2-<pid>.json` per running Mnemo2 (port, token, open project), read by the helper and by every instance's Mission Control; the shared-service lease dir `models/` (a `service.json` plus one `lease-<pid>.json` per attached instance); `heavy/` and `endpoint-<hash>/` hold the machine-wide file-lock slots and the shared 429 cooldown |
| `models/` | the embedding models every instance shares, downloaded once (`mnemo-models` and the in-process fallback load them from here) |
| `knowledge/` | the machine knowledge tier: `how/` and `decision/` records every project indexes read-only and shows as `[machine]`, written with `memory_write` `scope: "machine"` |
| `index-staleness.jsonl` | the index-repair log (last section) |
| `laya/training/` | the routing hint's log (`dispatch_routing.jsonl`) and the learnings import record |

The system prompts (preamble, workflow lifecycle, app rules, tool strategy, memory records, per-state workflow guidance) and the tools-array descriptions are compiled constants — not configurable per install. Installs predating the rename are migrated from `~/.myharness` automatically on first launch.

**Live settings.** A running Mnemo2 watches the four live files — `config.toml`, `endpoints.toml`, `keys.toml` and `mcp.toml` — and applies a hand edit (or another instance's save) through the same live-apply a Settings save uses, in every open window and without a restart; the window shows `Settings changed in another window or by hand; reloaded.` A file with a syntax error keeps the old config live and the toast names the file and the parser's error. An instance's own save is recognised by content fingerprint, so it never reloads twice. `projects.toml` is not live config — a hand edit there is read the next time a window loads its project list.

## config.toml

### Memory and context

`config.toml` holds the defaults, safety mode, the `[memory]` retrieval knobs — recency-decay half-life, per-query cap, derived per-class cap, digest budgets — and the `[context]` compaction knobs.

`[context]` holds `summarize_at_fill_rate` (the fraction of the window that triggers summarization) and `preflight_compact` / `compact_headroom_tokens` (defaults on / 32 000), which enable aggressive keep_recent=3 compaction once a session exceeds its remaining headroom before each provider call.

The automatic compaction-limit fallback (no config key of its own): a compaction pass that still leaves the conversation at/over the effective threshold temporarily RAISES the effective limit, +10% per failed pass and cumulative (x1.1, x1.2, ..., at most 10 steps), never at or above the true window (`max_tokens - max(compact_headroom_tokens, 1)` - the one-token floor holds even for a degenerate `compact_headroom_tokens = 0`); every raise is announced in the transcript and logged, and the limit resets to the configured dial once a compaction fits at the un-raised threshold (also on `/new`, or when the model is swapped), so a boundary session continues instead of re-compacting until the bounded abort while the provider's hard window stays hard (a genuine provider length error is still an error).

### Context-economy levers

The **context-economy levers** are ON by default (2027-01-25 — saving tokens is the expected behaviour; uncheck one in Settings → Savings to opt out) — `[general.optimizer]` in `config.toml`, every flag `true` by default and omitted while default: `delta_reads` (a whole read of a source file over 500 lines serves its signature outline, so the agent reads the region it needs with `start_line`/`max_lines` instead of up to 500 lines it mostly won't use; smaller files are served whole), `compress_output` (collapse known command families — `cargo`, `npm`/`yarn`/`pnpm`, `pytest`, `go` — to their signal lines, dedup repeats, and redact credentials on every line the compactor serves — output it never sees passes through verbatim), `archive` (archive tool results at/above `archive_min_chars`, default 20 000 chars, keep a preview in context, and retrieve the full text later with the always-advertised `expand_result` tool by id or keyword), `compaction_survival` (archive the region a summary is about to drop as a checkpoint, hand the summarizer the decisions seen so far as a must-preserve block, and leave a post-compaction digest note naming the checkpoint), `quality_score` (grade the context S–F from how full the window is, shown in the ctx hover popup) and `lean_output_nudge` (past `lean_output_fill_pct` fill — default 25 — ride one lean-output steering line on the volatile tail so the cached prefix is never touched) and `recall_delta` (a repeat auto-recall of a memory already injected in this session renders a compact reference — tier, title, stable id, score, `unchanged since injection (turn N)` — instead of re-sending its 160-char snippet, and an ALL-elided set — every row already injected, the set unchanged since its last sighting — collapses into ONE sentinel line, `N recalled memories unchanged since injection (first at turn M); re-read with memory_search if needed.`, instead of N references; the reference names the memory for `memory_search`, because the volatile tail is popped right after every request, and a new, changed, or post-compaction recall still arrives in full).

Further knobs: `compress_min_chars` (default 2 000), `nudge_cooldown_requests` (default 10, shared by both nudges) and `compress_extra_commands` (extra command prefixes to compress). Every lever writes a row to the `savings_events` ledger so its cost/benefit is auditable; the Savings card on the Cost tab reads that ledger back per project. With a flag off its code path is byte-identical to the pre-lever behaviour. **Settings → Savings** edits all seven flags and the four knobs from inside the app — the same keys, saved to `config.toml` (the section stays omitted while every value is at its default), with a change taking effect on the next tool call and no restart.

### Machine-wide limits

The **heavy-command limit** — `[general.machine] heavy_commands` in `config.toml`, edited in **Settings → Machine** (All projects) — bounds how many heavy commands may run AT ONCE across every Mnemo2 instance on the computer (plan d3336a8a). Default 2; the range is 1-16. Heavy means the session's own check commands (`.coding/checks.toml`), `cargo` followed by `build`/`test`/`clippy`/`check`/`doc`/`bench` (flags before the subcommand allowed), `npm`/`npx`/`pnpm`/`yarn` followed by `test`/`vitest`/`tsc` or by `run` + a `build*`/`test*`/`check*` script, or by a bare `build*`/`test*`/`check*` script name (yarn and pnpm run that script without `run`), `vitest`/`tsc` themselves, and every harness-run verification and Mnemo2 proof run. A command line is split on `;`, `|`, `&` first, so `git status; cargo test` counts.

Slots are OS file locks (`std::fs::File::try_lock`) on `~/.mnemo/run/heavy/slot-<i>.lock`: a command takes the first free one and polls every 500 ms otherwise. Nothing needs a daemon — a crashed holder releases its lock when its process dies, so the machine can never be wedged shut, and an unusable slot directory degrades to running unslotted. The wait happens BEFORE the command's silence and total deadlines start, so a build queued behind another instance's build is never killed as silent; the live view announces `waiting for a build slot (N in use on this machine)...` once, and a wait of 2 s or more lands `NOTE: waited 1m20s for a build slot.` in the result (the shell / job log / check block). A hand-edited out-of-range value is clamped to 1-16 on load; the Settings dialog rejects it instead. The same page shows free disk space (`Free disk: N GB on C:`) for the open project's volume and, when it differs, the config dir's — read-only and refreshed each time the page opens.

The **shared Rust build cache** needs no setting (plan d3336a8a): when `sccache` is on `PATH` (install it with `cargo install sccache`), every agent command, harness verification and Mnemo2 proof run gets `RUSTC_WRAPPER` pointing at that binary, so the machine compiles a dependency graph once instead of once per instance. Mnemo starts the cache server itself, detached — `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` on Windows, its own process group on Unix — and never inside a command's kill-on-close tree, so ending one build cannot take the server away from the others still compiling through it. A `RUSTC_WRAPPER` you set yourself always wins, and with no `sccache` on `PATH` nothing is set - neither case is a failure. The wrapper is only handed out once a server answers (the start succeeded, or `--show-stats` exits 0); otherwise it stays unset. A confirmation older than a minute keeps the wrapper while the server is re-checked in the background — `cargo` folds the wrapper into its fingerprints, so dropping it for one command would rebuild the whole target dir — and only a check that actually fails turns it off: one warning line, and it stays off for the rest of the process until opening Settings re-probes the cache. `sccache`'s own idle timeout (`SCCACHE_IDLE_TIMEOUT`, 600 s by default) ends the server once nothing has used it, so no watchdog runs. The Machine page shows which of the two is true (`Shared Rust build cache: sccache (<path>)` or the install hint); `sccache` is resolved at the first command and again on every Settings read, so an install done while the app runs applies without a restart.

### Routing hint

The lead picks each worker's tier. A dispatch with `tier = "auto"` runs on the tier similar finished steps ended on — a kNN vote over the finished steps logged in `laya/training/dispatch_routing.jsonl` — when at least `knn_min_rows` (30) labelled steps exist and the top tier's share is at least `knn_min_share` (0.80); otherwise it runs on `fallback_tier`, or on `high` for a `review_risk` "high" dispatch or a bug_fixing plan. An explicit tier always runs as given, and when a cleared hint disagrees with it the dispatch result adds one line: `Routing hint: past similar steps finished at high (share 0.86); you chose routine.` Settings → Tiers shows the learned-step count and a Show/Hide choice; the settings themselves are the `[routing]` table in `mnemo2.toml` below.

The classifier Mnemo used to ship is gone. On start Mnemo deletes its download (`~/.mnemo/laya/{bin,venv,hf,markers}`, plus `finetune-*`, `server-*.log` and `uv-download-*` leftovers), the retired training logs and `~/.mnemo/run/laya`, and keeps `laya/training/dispatch_routing.jsonl` and `laya/training/learnings_imports.json`. Old `[general.laya]` and `[general.routing]` tables are ignored on load and dropped on the next save.

### [claude_lead]

`agents_without_prompt` lists the Claude Code agent types that run without asking while Claude Code leads a Mnemo2 project (default `["Explore", "claude-code-guide"]`). See [the plugin README](../mnemo2/plugin/README.md).

### Retired keys

Keys the retired Mnemo1 app wrote are ignored on load: `[general] auto_compact_on_plan_complete`, the `[ui]` chat display toggles, `[ui.steering_notes]` and `[ui].show_delegation_notes`. The retired `[general.laya]` and `[general.routing]` tables are ignored as a whole and dropped on the next save (see Routing hint above).

## endpoints.toml

### Endpoints and models

`endpoints.toml` holds the endpoints, their models and pricing — the Settings → Savings model field is an editable combobox listing the models the configured endpoints serve, annotated with their endpoint names, plus free typing for anything else. Each endpoint declares a kind — `openai`, `local`, or `anthropic` for the native Messages API, which also accepts an optional `workspace_id` sent as the `anthropic-workspace-id` header on every request so usage is attributed to a specific workspace.

Models inside an endpoint are plain ids (`models = ["gpt-4o"]`) or per-model tables (`[[endpoint.models]]`) with their own `max_context`, `max_output_tokens`, `reasoning_effort` default, and `reasoning_efforts` allow-list — a single endpoint can host models with different token budgets and reasoning surfaces. The per-model `reasoning_effort` (settable on each model row in Settings → Endpoints) wins over the endpoint's value when set; unset inherits the endpoint's (then the app default `max`).

An endpoint can call OpenAI's Responses API instead of chat/completions with `use_responses_api = true` (`Settings → Endpoints` shows it under Advanced; unset defaults to `false`). A model table overrides it (model-level wins: `Some(false)` keeps that model on chat/completions at a Responses endpoint; unset inherits), which is the path for reasoning models such as `gpt-6.3-astra` that reject function tools combined with `reasoning_effort` on `/chat/completions` but accept the pair on `/responses`. The per-model control is Inherit/On/Off in the model row's details.

`[models.planning|executing|bug_fixing|reviewing|complete|subagent|skill]` are per-task model slots for applications that embed the engine's plan-first workflow. Mnemo2 does not read them: its lead uses the model chosen in the composer, and each worker uses its tier's model.

The `summarize` slot is a dedicated consumer outside that chain: it routes compaction summaries (auto-compaction) to its model; unset (or dangling) rides the turn's model. Caveat: the summarize model's own context window is never consulted — the whole to-summarize region is sent to it, so pick a cheap model whose window covers your largest contexts (a too-small window fails the compaction; the turn continues — compaction is never a blocker).

Base URLs are forgiving: a missing trailing `/` is auto-appended on save.

An endpoint also takes an optional `max_concurrent` (`openai`/`local` kinds only; Settings → Endpoints calls it "Max requests at once (all windows)"), the machine-wide cap on requests in flight to it — empty means unlimited, `0` is rejected and 64 is the ceiling. Every Mnemo2 instance on the machine shares the cap through OS file-lock slots in `<config dir>/run/endpoint-<hash>/`, held from just before the send until the response body is fully read; a crash releases them. A 429 writes a shared cooldown next to those slots (`Retry-After`, else 30 s) that every instance waits out before its next send, at most 5 minutes per wait. A folder that cannot be used degrades to sending unlimited, with one log line.

Models whose tokenizer emits its stop boundaries as raw text (GLM-5.3's role tags + newline cascades) are fixed by config, not code: `stop_boundary_strings` on the endpoint or a model entry (model-level wins) lists the boundary strings — they ride the request `stop` list ahead of your own `stop` sequences and also arm the client-side stream guard that cuts a runaway stream at the first boundary; the same strings are escaped to a visible `⟦raw:\uXXXX…⟧` marker in tool-result messages (serving layers may strip them from request input too — the model then can't see them in tool results) and restored to the raw token by the file tools on write, so token-containing files round-trip read → write unchanged; pair with `stop_token_ids` for servers that honor token ids (the GLM-5.3 example: the four role-tag boundaries plus the `\n\n\n\n`/`\n\n\n` cascades, and ids `[151329, 151330, 151336]`).

The effort dropdown's `off` choice has the same escape hatch: `reasoning_effort_off_wire` on the endpoint or a model entry (model-level wins) sets the wire value `off` encodes as — unset, the built-in default applies (DeepSeek-family model names → `none`, the enum's explicit thinking-off variant; everyone else omits the field), so a renamed or fine-tuned DeepSeek model that needs the mapping the name-based default can't see is fixed by config. Aliases and fine-tunes are covered — resolution is by config, never by model-name prefix.

Strict tool schemas are capability-gated per endpoint: `supports_strict_schema` on an endpoint entry overrides the kind default (`openai` kinds enforce, `local`/`anthropic` don't) — set it `false` for an OpenAI-kind endpoint behind a litellm/vertex-class proxy that rejects the field, or `true` for a local endpoint that enforces it. When the effective value is true, the mutation/plan tools (`file_edit`, `file_write`, `file_append`, `convert_line_endings`, `create_plan`, `update_plan`, `complete_step`, `abandon_plan`, `finish`) are advertised with `"strict": true` and their schemas normalized to strict-legal form (every property required, optional ones nullable, `additionalProperties: false`) — the tools' forgiving argument forms keep working unchanged, and read-only tools stay unnormalized.

### Tiers

`endpoints.toml` holds five `[[tier]]` entries in fixed order: `trivial`, `routine`, `medium`, `high`, `escalate`. Each has an id, a name, a definition and an ordered list of models. A worker runs on its tier's first available model; an empty tier falls back to the nearest cheaper tier that has one; `escalate` is only for moving a worker that keeps failing, never a first pick. Edit them in Settings → Tiers.

A tier except `escalate` may also carry `claude_agent = "opus" | "sonnet" | "haiku" | "fable"` (omitted by default, set in Settings → Tiers with the "Run as" choice). While an external Claude Code lead leads the team, a dispatch that settles on such a tier is handed to the lead's own Claude Code agent on that model instead of a Mnemo worker session: Mnemo still prepares the worktree and branch, gates and routes the step, and the agent gate allows the lead's Agent calls without asking, but no Mnemo session starts — Mnemo finishes the worker when the agent ends (its last message becomes the report; the lead calls `team_agent_done` only to mark a run failed or give a fuller report), and review and merge stay the normal Mnemo flow. If the lead leaves while such a worker waits for its agent or its agent has stalled, the worker is handed back as an interrupted Mnemo worker that `team_resume` restarts on the tier's models. Without an external lead attached the tier resolves to its models exactly as before; `escalate` rejects the key at validation ("the escalate tier cannot run as a Claude Code agent").

## keys.toml

`keys.toml` holds one `[<endpoint>]` table per endpoint with an `api_key`, plus the MCP OAuth tokens under `[mcp-<server>]`. It is written atomically and restricted to the current user (a user-only DACL on Windows, mode `0600` on Unix).

### Where API keys are stored

`[general] key_storage` in `config.toml` says where endpoint API keys live: `file` (the default) keeps them as plain text in `keys.toml`; `keychain` keeps each one in the OS keychain — the Windows Credential Manager (a generic credential named `<endpoint>.mnemo`) or the macOS login Keychain (service `mnemo`, account the endpoint name). In keychain mode `keys.toml` still lists every endpoint that has a key, but its value is only a reference, `api_key = "keychain:<endpoint>"`, so a hand edit can see which keys exist without seeing them. The key is off by default and omitted from `config.toml` while it is `file`, so existing setups write exactly what they always did.

Switch it on **Settings → Safety**, which has its own Save button. Switching moves every endpoint key to the new place, and back again when switched off, and never loses one: the new place is written first (the keychain items, or the plain-text file), and only then is the old place cleared. If a save fails part-way, no file changes and the keychain items it already wrote are put back as they were (a new item is deleted, a replaced one gets its old key back). Hand-editing `key_storage` does not move anything; it only decides where keys added later go. The option is available on Windows and macOS only: elsewhere the Safety page shows it disabled with a note, and Mnemo builds without a keychain library.

**Names that differ only in letter case.** The Windows Credential Manager does not tell `OpenAI` and `openai` apart, so two endpoints whose names differ only in letter case cannot both keep their key in the keychain: such a save is refused with a message naming both; rename one of them. Renaming one endpoint to a different letter case (`OpenAI` → `openai`) is fine and keeps its key.

**MCP OAuth tokens stay in `keys.toml`** in both modes: they are rewritten on every token refresh and are not endpoint keys.

**An unreadable reference.** A `keychain:<endpoint>` reference the keychain cannot answer — the item was deleted outside Mnemo, access was denied, or `~/.mnemo` was copied to another computer or OS — is never dropped and never replaced: it stays in `keys.toml` unchanged, that endpoint is treated as having no key, and the Safety page lists its name. Enter the key again on the Endpoints page to fix it: it goes into the keychain on Windows and macOS, and into `keys.toml` as plain text on other systems, which have no keychain to put it in. Switching back to `file` is refused while such references exist (`These keys are in the OS keychain but cannot be read: <names>. Enter them again on the Endpoints page, then switch.`), because their keys could not be moved.

**macOS access prompts.** macOS may ask whether Mnemo may use a keychain item, especially after an unsigned or rebuilt binary (the item's access list names the build that created it). Mnemo remembers every keychain answer for the rest of the process (a key it read or wrote, a missing item, a refused access), so it asks at most once per key per run; choose **Always Allow** to stop the prompt for that build. A key restored or allowed outside Mnemo while it runs is therefore seen after a restart, or at once when it is entered again on the Endpoints page.

## mnemo2.toml

Mnemo2's own settings, kept apart from the shared `config.toml`.

```toml
[routing]
mode = "off"                 # off | shadow | suggest | auto (Settings → Tiers)
knn_min_share = 0.80         # the hint shows only when its top tier holds at least this share of the votes
knn_min_rows = 30            # the hint shows only after this many finished steps carry a tier
fallback_tier = "routine"    # the tier auto uses when no routing hint clears
min_words = 20               # fewest words a dispatch needs for the hint to answer
nudges = true                # send escalation nudges to the lead
cost_notice_usd = 2.0        # tell the lead when one worker passes this cost, then at each doubling; 0 = off
agent_hand_back_minutes = 30 # minutes the Claude Code lead may be away before its agent workers are handed back; 0 = at once

[window]
close = "auto"               # auto | tray | quit (Settings → Appearance)
```

The `mode` values (`off` is the default):

- `off` ("Hide hints") — no `Routing hint:` line and no escalation notices. Every dispatch is still logged.
- `shadow` and `suggest` ("Show hints") — the `Routing hint:` line shows, and escalation notices reach the lead as advice: the lead makes the move.
- `auto` ("Show hints") — the hint line shows, `tier` may be omitted on `team_dispatch` and a dispatch without one uses the hint (else `fallback_tier`), and Mnemo moves a failing worker up the ladder by itself; it also resumes a worker after a provider usage limit.

Every mode logs every dispatch: the route row with its text, the outcome row and any reroute rows go to `dispatch_routing.jsonl`, so the hint keeps learning with hints hidden. Settings → Tiers offers **Show hints** and **Hide hints**: Hide writes `off`, Show writes `suggest` from `off`, and a mode that already shows hints is kept exactly as it is.

`[window] close`: `auto` hides to the tray when Claude Code started Mnemo2 and quits otherwise; `tray` always hides; `quit` always quits.

## MCP servers

MCP servers live in `mcp.toml` — `[[server]]` entries with a name and exactly one transport: `command` + `args` (stdio, e.g. `npx -y @modelcontextprotocol/server-filesystem`) or `url` (+ `headers_env`) for remote servers. Secrets never enter the file: `env` and `headers_env` carry environment variable NAMES whose values are resolved from the environment at connect time. Each enabled server exposes its tools as a deferred `mcp.<name>` group (one index-line until the agent calls `load_tools`), and every MCP tool call is approval-gated. Settings → MCP edits the set and has a Test button (connect + list tools); saves apply to agents built afterwards — a restart always picks them up. Two per-server knobs: `trusted = true` skips the per-call approval prompt for that server's tools (auto-approve for servers you trust), and `idle_timeout_secs` drops a cached connection that has been idle that long, re-establishing it lazily on the next call (omit it to keep connections until they fail).

MCP config is two-scope: the installation-wide `~/.mnemo/mcp.toml` is union-merged with an optional per-project `.coding/mcp.toml` — the project file wins by name (same philosophy as skills: global baseline, project overrides). The Settings → MCP list tags each server with its source, and a save splits entries back into their files. Remote servers can authenticate with OAuth 2.1 (`auth = "oauth"` + a pre-registered `client_id`; optional `scopes`): Connect opens the browser login (PKCE S256, loopback redirect), tokens live in `keys.toml`, and expired access tokens refresh automatically on 401. Servers that advertise prompts and resources also expose `mcp__<server>__get_prompt` / `mcp__<server>__read_resource` agent tools (capability-gated, registered at reveal); server-initiated `sampling/createMessage` requests are declined with a standard JSON-RPC error so servers never hang.

## Per-project state

Per-project state lives in `<project>/.coding/` — knowledge files, plans, review reports, the backlog (`.coding/backlog.jsonl`, git-union-merged across worktrees), the memory + knowledge-graph databases (both git-ignored, rebuildable caches), and the skills (`.coding/skills/`, seeded at init from the app's embedded baseline — write-if-missing, so project-specific edits are preserved and deleted files self-heal on the next init). Creating a project also MERGES the app-owned `.gitignore`/`.gitattributes` entries — the cache/scratch ignores, `.worktrees/`, and the backlog's `merge=union` attribute — into whatever the project already has: only lines not already covered are appended, existing user lines are never reordered or overwritten, and a re-run is a byte-identical no-op.

Mnemo2 keeps its own per-project state in `.coding/mnemo2/`: `lead.json` (the lead's model, effort and transcript), `team.json` (the worker ledger and the live-worker cap), `preferences.json` and `transcripts/`. The folder carries its own `.gitignore` (`*`) and is trusted only when its `owner` stamp matches this machine's `state-owner-id`.

## OpenSpec specs

The current-state specs shown in the Specs tab live in `<project>/.coding/openspec/specs/<capability>/spec.md`, and the plan board reads an optional `<project>/.coding/openspec/config.yaml` (loader `src/app/openspec/schema.rs`). A missing file is the empty configuration; unknown keys load with a warning. Every key is optional:

| Key | Default | Meaning |
| --- | --- | --- |
| `source_roots` | `[]` | Directories whose source files must have an owning capability, as directory globs such as `crates/*/src`. Empty switches the unowned-file lint off. |
| `ungoverned` | `[]` | Paths and globs deliberately owned by no capability — generated code, entry points, glue. Exempt from the unowned check. |
| `strict_ownership` | `false` | Refuse a plan step that names an unowned file, instead of only warning about it. |
| `governed_files` | `{}` | Capability name → repo-relative files whose change needs a spec delta for that capability. An entry may be a glob: `*` matches within one path segment, `**` any number of segments, `?` one character; an entry without a glob character is an exact path. |
| `behaviour_signals.data_files` | `[]` | Globs of data files whose newly added keys are a behaviour signal at merge. |
| `behaviour_signals.version_patterns` | built-in save-version pattern | Regexes naming a save/format/schema version line; the default matches `save_version`, `format_version` or `schema_version` followed by `:` or `=`, case-insensitively. An added matching line is a behaviour signal at merge. |

Example — a simulation project where the monsters capability owns a whole directory tree and a few files are deliberately unowned:

```yaml
schema: spec-driven
governed_files:
  monsters:
    - crates/fg_sim/src/world/creatures/**
  factories:
    - crates/fg_sim/src/world/factories/**
source_roots:
  - crates/*/src
ungoverned:
  - crates/fg_sim/src/main.rs
strict_ownership: false
behaviour_signals:
  data_files:
    - crates/fg_sim/data/*.json
  version_patterns:
    - '(?i)save_version\s*[:=]'
```

The ownership report names four kinds of gap: **unowned** (a source file under a `source_roots` directory that matches no `governed_files` entry and no `ungoverned` entry), **multi-owned** (a file two capabilities claim — reported, never refused), **capabilities without files** (a spec that owns no file at all) and **dead entries** (a `governed_files` entry that matches nothing). `plan_create` and `plan_update` warn about every unowned file a step names, and refuse the step when `strict_ownership` is true. Specs themselves are not configured here: every capability's `spec.md` ends with a `## History` section written by plan closes, and a plan's `spec_edits` carry prose changes to sections such as Purpose (see [FEATURES.md](./FEATURES.md)).

## Index-staleness log

The **index-staleness log** (`~/.mnemo/index-staleness.jsonl`) records every stale-index repair: one JSON line per stale file, written by `search` / `search_read` (the FTS content index) and `graph_search` (the symbol index). Only staleness writes records — a clean search leaves the file untouched, and the file does not exist until the first record. Each line carries `ts` (unix millis), `tool`, `action` (`inline-reindex` when the file was repaired in the same call, `surfaced-only` when the repair was refused — staleness above the inline-repair ceiling), `path` (project-relative), the evidence `mtime_index` / `mtime_disk` / `size_disk` (omitted when unknown), and `cause`: `content-edit` (the bytes changed), `touch` (mtime moved, hash identical — a save-all, a checkout, a formatter), `line-ending-flip` (CRLF↔LF), `unindexed` (no index row yet), `vanished-or-unreadable`, or `mtime-drift` (no hash evidence — above the inline-repair ceiling only; the classification hash is the indexer's and is skipped above the ceiling, so the log never out-costs the repair it explains). The log is append-only, capped at 512 KB, and rotates to `index-staleness.jsonl.1` once past the cap (one backup kept). When records were written the tool note names the first three paths and appends `; full list: index-staleness.jsonl` — e.g. `jq -r 'select(.cause=="touch") | .path' ~/.mnemo/index-staleness.jsonl` lists every file that was only touched, and the same read answers "when" (`ts`) and "was it repaired" (`action`).
