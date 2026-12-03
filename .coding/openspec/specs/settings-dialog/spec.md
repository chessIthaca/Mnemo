# Settings dialog

## Purpose
How Mnemo2's settings dialog protects unsaved edits when the user closes it or moves to another page.

## Requirements

### Requirement: Leaving with unsaved edits asks first
The settings dialog SHALL ask for confirmation before closing or switching pages while any page holds unsaved edits, and SHALL close or switch without asking when none does.

**Why:** The dialog used to drop a page's edits on close without asking, and the loss was silent because the save button lived on the page the user had already left. One guard at dialog level plus one inline confirmation covers every exit — close button, Escape, backdrop and rail switch — instead of one handler per page, which is how the first version missed paths.

**History:**
- 2026-11-05 · added · plan 5aac2023 "Settings dialog: closing or switching pages asks before dropping unsaved edits" · The settings dialog SHALL ask for confirmation before closing or switching pages while any page holds unsaved edits,… · [change](../../changes/archive/2026-11-05-5aac2023-settings-dialog-closing-or-switching-page/)

#### Scenario: Close with unsaved edits
- **WHEN** a settings page has an unsaved edit
- **WHEN** the user presses the close button, Escape or the backdrop
- **THEN** the dialog stays open and asks to discard unsaved changes
- **AND** Keep editing keeps the edit
- **AND** Discard changes closes the dialog

#### Scenario: Switch page with unsaved edits
- **WHEN** a settings page has an unsaved edit
- **WHEN** the user picks another page in the rail
- **THEN** the page does not change until the user chooses Discard changes

#### Scenario: No unsaved edits
- **WHEN** no settings page has an unsaved edit
- **WHEN** the user closes the dialog
- **THEN** the dialog closes at once

### Requirement: Model prices have one editor
Mnemo2's settings dialog SHALL edit model prices only with each model on the Endpoints page, and the Savings page SHALL NOT offer a pricing table.

**Why:** The user found two places to set a model's price — the model's row on the Endpoints page and the Savings page's table — and both wrote the same `[[pricing]]` rows in `endpoints.toml`. Two editors for one value meant a save on one page could overwrite an edit made on the other, and the user asked for the one beside the model, so the Savings page now points there instead of offering a second state.

**Decisions:**
- Prices are edited only with each model on the Endpoints page; the Savings page keeps no pricing table (plan 9adee90a).

**History:**
- 2026-11-05 · added · plan 9adee90a "Mnemo2 prices are set in one place: with the model on the Endpoints page" · Mnemo2's settings dialog SHALL edit model prices only with each model on the Endpoints page, and the Savings page SHALL… · [change](../../changes/archive/2026-11-05-9adee90a-mnemo2-prices-are-set-in-one-place-with-t/)

#### Scenario: Savings page points to Endpoints
- **WHEN** the user opens the Savings page
- **THEN** no pricing table is shown
- **AND** a line says prices are set with each model on the Endpoints page

### Requirement: Idle compaction has an on/off switch
The Savings page SHALL show an "Idle compaction" switch that is on by default, and saving it SHALL turn idle compaction on or off without a restart.

**Why:** Claude Code compacts an idle conversation, while Mnemo compacted only when the context filled or on a manual /compact, so a conversation left idle past its prompt cache's lifetime resent the whole cold context at the uncached rate on its next message. The switch is on by default because that saving is otherwise pure waste, and it lives on the Savings page so it can be turned off when a summary would lose what the conversation needs.

**History:**
- 2026-11-10 · added · plan 02b200ad "Idle compaction: an idle conversation whose cache has gone cold is summarized…" · The Savings page SHALL show an "Idle compaction" switch that is on by default, and saving it SHALL turn idle compaction… · [change](../../changes/archive/2026-11-10-02b200ad-idle-compaction-an-idle-conversation-whos/)

#### Scenario: Default is on
- **WHEN** the user opens Settings → Savings on a config that never set idle_compaction
- **THEN** the Idle compaction switch is on

#### Scenario: Switching it off is saved
- **WHEN** the user switches Idle compaction off and saves
- **THEN** config.toml holds idle_compaction = false under [general.optimizer]
- **AND** agents stop idle compaction without a restart

### Requirement: Settings has an About page
The Settings dialog SHALL have an About page that shows the running Mnemo2 version, its MIT license, a link to the source code, and the open-source projects Mnemo2 is built on with their licenses.

**Why:** Mnemo1 had an About page with the running version and the licences and Mnemo2 had none, so a bug report could not say which build it came from and the MIT obligations of the projects Mnemo builds on were shown nowhere in the app. Porting the behaviour rather than the React code keeps the two apps' feature lists aligned while Mnemo1 is retired.

**History:**
- 2026-11-11 · added · plan 09d6fe1f "Port Mnemo1's remaining app features to Mnemo2" · The Settings dialog SHALL have an About page that shows the running Mnemo2 version, its MIT license, a link to the… · [change](../../changes/archive/2026-11-11-09d6fe1f-port-mnemo1-s-remaining-app-features-to-m/)

#### Scenario: Reading the version
- **WHEN** the user opens Settings and picks About
- **THEN** the page shows the version of the running app
- **AND** the page lists the open-source projects with their licenses

### Requirement: The Safety page edits the git commands that always ask
The Safety page SHALL show the git subcommands that always make the lead ask before running them ([git] core_operations) as an editable list, and saving it SHALL apply to the open lead's next git command without a restart.

**Why:** The list of git subcommands that always ask (`[git] core_operations`) could only be edited in Mnemo1's settings, and Mnemo1 was being retired; the user chose (2026-11-11) to move it to Mnemo2's Safety page rather than lose it. Saving applies without a restart because the lead already running is exactly who needs its next `git push` to ask first.

**Decisions:**
- The git approval list moves to Mnemo2's Safety page instead of staying in Mnemo1 (user choice, 2026-11-11, plan 6cff7165).

**History:**
- 2026-11-11 · added · plan 6cff7165 "Mnemo2 Safety page: edit the git commands that always ask" · The Safety page SHALL show the git subcommands that always make the lead ask before running them ([git]… · [change](../../changes/archive/2026-11-11-6cff7165-mnemo2-safety-page-edit-the-git-commands/)

#### Scenario: Default list
- **WHEN** the user opens Settings → Safety on a config without a [git] section
- **THEN** the git field shows merge, push

#### Scenario: Saving a new list
- **WHEN** the user enters merge, push, rebase and saves
- **THEN** config.toml holds core_operations = ["merge", "push", "rebase"] under [git]
- **AND** the open lead asks before its next git rebase without a restart

#### Scenario: A malformed entry is refused
- **WHEN** the user enters push --force and saves
- **THEN** the page shows an error naming the entry
- **AND** config.toml is unchanged

### Requirement: Settings has a Machine page
The Settings dialog SHALL have a Machine page under All projects that edits how many heavy build and test commands may run at once across every Mnemo2 instance on the machine, and SHALL show whether a shared Rust build cache (sccache) was found and the shared model host's status.

**Why:** The user runs several Mnemo2 instances at once, one per project, and before this each was an isolated process that knew nothing about the others: three instances could each start a heavy cargo build and overload the machine. The Machine page holds the machine-wide limits — heavy commands at once, the shared build cache, the shared model host — under All projects, because they are properties of the computer rather than of the open project.

**Decisions:**
- Machine-wide limits live under All projects, not under a project's settings, because every instance on the machine shares them (plan d3336a8a).

**History:**
- 2026-11-20 · added · plan d3336a8a "Many Mnemo instances on one machine: shared model host, machine limits, shared…" · The Settings dialog SHALL have a Machine page under All projects that edits how many heavy build and test commands may… · [change](../../changes/archive/2026-11-20-d3336a8a-many-mnemo-instances-on-one-machine-share/)

#### Scenario: Changing the build limit
- **WHEN** the user sets Builds and tests at once to 1 and saves
- **THEN** config.toml carries [general.machine] heavy_commands = 1
- **AND** every running instance applies it to the next heavy command

### Requirement: The Models page says what the embedding models are for
The Models page SHALL describe the memory embedding model as serving memory search over specs, decisions, bugs and HOW records, plan, review and backlog summaries, and routing and failure-triage examples, and SHALL describe the code-search model separately.

**Why:** The embedding section named models without saying what they embedded, so a user could not tell which model a memory search or a code search used, and a slow or wrong search gave nothing to look at. Naming the memory model's jobs — memory search, plan and review summaries, routing and failure-triage examples — and keeping the code-search model separate answers the question a user actually brings to the page.

**History:**
- 2026-11-20 · added · plan d3336a8a "Many Mnemo instances on one machine: shared model host, machine limits, shared…" · The Models page SHALL describe the memory embedding model as serving memory search over specs, decisions, bugs and HOW… · [change](../../changes/archive/2026-11-20-d3336a8a-many-mnemo-instances-on-one-machine-share/)

#### Scenario: Reading the Models page
- **WHEN** the user opens Settings > Models
- **THEN** the embedding section names memory search, routing examples and code search with their models

### Requirement: The Tiers page offers Run as a Claude Code agent
Each tier card except escalate SHALL offer a Run as choice between Mnemo models and a Claude Code agent with Opus, Sonnet, Haiku or Fable, saved with the ladder.

**Why:** The user leads Mnemo projects from Claude Code and keeps high-risk steps on Claude agents outside Mnemo's worker flow, and every such launch otherwise needed the plugin's gate-agent hook; they asked for the choice in the Tiers dialog. The choice is saved with the ladder so a tier carries it as one setting, and escalate is excluded because it is escalation-only and never a first pick.

**History:**
- 2026-11-22 · added · plan e21c4820 "A tier can run as a Claude Code agent (Opus, Sonnet, Haiku, Fable)" · Each tier card except escalate SHALL offer a Run as choice between Mnemo models and a Claude Code agent with Opus,… · [change](../../changes/archive/2026-11-22-e21c4820-a-tier-can-run-as-a-claude-code-agent-opu/)

#### Scenario: Choose Opus for high
- **WHEN** the user picks Claude Code agent — Opus on the High card and saves
- **THEN** endpoints.toml stores claude_agent opus on the high tier
- **AND** the lead preview shows the agent suffix on the High line

### Requirement: The Run as hint says how agents are followed
When a tier runs as a Claude Code agent, the Tiers page hint SHALL say that Mnemo follows the agent through its transcript and that the tier's models are used otherwise.

**Why:** Choosing "Run as Claude Code agent" raises the next question on the spot: who watches the agent, since it runs in the lead's own runtime rather than in a Mnemo session. The hint answers it on the same card — Mnemo follows the agent through its transcript — and states the other half, that the tier's models are still what a dispatch resolves to when no agent leads.

**History:**
- 2026-11-22 · added · plan ca7f2177 "Claude Code agent workers are observable and work like Mnemo workers" · When a tier runs as a Claude Code agent, the Tiers page hint SHALL say that Mnemo follows the agent through its… · [change](../../changes/archive/2026-11-22-ca7f2177-claude-code-agent-workers-are-observable/)

#### Scenario: Hint
- **WHEN** the user picks a Claude Code agent in Run as
- **THEN** the hint says Mnemo follows the agent through its transcript

### Requirement: The Tiers page offers an agent effort
When a tier runs as a Claude Code agent, its card SHALL offer an Agent effort choice of Default, low, medium, high, xhigh or max, saved with the ladder; choosing Mnemo models SHALL clear it.

**Why:** Once a tier can run as a Claude Code agent, the effort the agent thinks at is part of what the tier means, and setting it at each agent launch would decouple it from the tier it belongs to. The card offers it only when an agent is chosen and choosing Mnemo models clears it, so the ladder cannot keep an effort that nothing reads.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · When a tier runs as a Claude Code agent, its card SHALL offer an Agent effort choice of Default, low, medium, high,… · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)

#### Scenario: Choose xhigh
- **WHEN** the user picks Claude Code agent Opus and Agent effort xhigh on High and saves
- **THEN** endpoints.toml stores claude_agent_effort xhigh on the high tier
- **AND** the lead preview names the effort

### Requirement: Saving tiers updates what the lead sees
Saving a changed tier ladder in Settings SHALL bump the tier revision, so an attached Claude Code lead's tool descriptions refresh and its next dispatch says the tiers changed.

**Why:** A Claude Code lead fetches its tool descriptions once per MCP session, so a tier edited in Settings after it connected stayed invisible: in FactoryGame the High tier had been switched to an agent and the lead never knew. Bumping the tier revision on save gives the lead a signal it can see in its tool descriptions and in its next dispatch, instead of requiring a restart to notice a settings change.

**History:**
- 2026-11-22 · added · plan e52e0be1 "The lead sees and follows the live tier setup" · Saving a changed tier ladder in Settings SHALL bump the tier revision, so an attached Claude Code lead's tool… · [change](../../changes/archive/2026-11-22-e52e0be1-the-lead-sees-and-follows-the-live-tier-s/)

#### Scenario: Save tiers
- **WHEN** the user changes a tier and clicks Save tiers
- **WHEN** Claude Code leads
- **THEN** the lead's next dispatch says the tiers changed

## Removed Requirements

### Laya needs one decision from the user
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": Laya is removed from the product. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-11-06 · added · plan 8106337a "Laya settings you don't have to tweak: one choice, a self-running check, no…" · The Tiers page SHALL ask only how much Laya helps pick the tier, and SHALL NOT offer inputs for confidence gates,… · [change](../../changes/archive/2026-11-06-8106337a-laya-settings-you-don-t-have-to-tweak-one/)
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · Laya is removed from the product. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

### The Laya check runs itself and shows progress
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": The Laya check is removed with Laya. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-11-06 · added · plan 8106337a "Laya settings you don't have to tweak: one choice, a self-running check, no…" · Mnemo2 SHALL check Laya when a project opens if the test set or checkpoint changed, SHALL show its progress like… · [change](../../changes/archive/2026-11-06-8106337a-laya-settings-you-don-t-have-to-tweak-one/)
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The Laya check is removed with Laya. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)
