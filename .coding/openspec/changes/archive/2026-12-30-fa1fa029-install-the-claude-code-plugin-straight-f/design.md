## Decisions

- 2026-12-30: no spec impact: config-files only: step 2 names docs/CONFIGURATION.md in its "Don't touch" list, and no config file behaviour changes. The agent-workers change is covered by the plan's spec deltas.
- 2026-12-30: spec impact none confirmed for ghMarket1: The new MarketplaceState member `published` is specified: this plan's agent-workers delta "The plugin and its helper are shipped, and Connect registers them" has the scenario "The GitHub marketplace is registered". The no-impact declaration was only for config-files. (signals: 1: public type: mnemo2/src/lib/claudeCode.ts: export type MarketplaceState = "missing" | "mnemo2" | "published" | "other";)

## Interfaces

- 2026-12-30: Step 1 owns `ready_plugin_dir`, `install_helper` and the subcommand `plugin-dir`; step 2 only names the command in JSON and changes `MarketplaceState`, `marketplace_state`, `connect_plan`, `connect_with` and the marketplace test in `claude_code.rs`. Step 2 starts after step 1 is merged.
