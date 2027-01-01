Claude Code leads Mnemo with less reading: plan_show answers short and names what it left out, and the lead guide loads at most 20,000 bytes with the rest in parts read on demand. Every Mnemo tool says whether it only reads, and a privacy page says in plain words what Mnemo stores and sends.

Why. Mnemo's plugin cannot be listed in Anthropic's plugin directory for now: the directory takes plugins that run on the user's computer only from Verified companies, and the user has none (2027-01-01). The plugin is installed from GitHub instead. The user chose to build what helps those users from the directory plan, and to drop what only the directory asks for: no launcher, no consent switches, no icon, no reviewer paper, no demo project, no directory check in CI, no extra release branch.

Facts.
- plan_show returned 7.07 million characters in 292 calls in eight days, median 22,388. Estimated on the 40 newest plan files, the short form below cuts the median from 14,454 to 2,544 characters.
- The lead skill `mnemo2/plugin/skills/mnemo-lead/SKILL.md` is 57,406 bytes and is loaded whole each time a lead starts. Its largest parts: the review and merge cycle 9.7 KB, tiers that run as a Claude Code agent 9.3 KB, notices 4.7 KB, project memory 4.3 KB, briefs 3.9 KB.
- Only tools that need approval carry MCP hints today (team_hosts, team_delete), and no tool has a title.

Decisions.
- plan_show works like team_status already does: a short answer, a last line that names the parts left out, `include` for those parts. `include` and `step` extend the short answer, so one call gives a reviewer the step in full together with the decisions and interfaces.
- team_hosts keeps its one `action` parameter. Splitting it was a directory rule only; it stays marked as changing and destructive, because one of its actions revokes a host.
- The lead skill changes its form, not its rules. Text moves word for word; no rule is dropped, softened or added, except the plan_show sentences this plan changes.
- The four steps share no file except `src-tauri/src/mnemo2/mcp_server.rs`, whose parts are divided in the interfaces, so they can run side by side.

Traps.
- `embedded_plugin_covers_every_plugin_file` (claude_code.rs) fails when a file under mnemo2/plugin is not listed in PLUGIN_FILES.
- The crates deny unwrap and expect outside tests; clippy runs on all targets.
- A file with text that looks like a real key or token is stopped by the secret scan. Use words, not sample keys.

Verification, each run as written in the checkout root: `cargo test --workspace --no-fail-fast`, `cargo clippy --workspace --all-targets`. Narrow runs while working: `cargo test -p mnemo --lib tool::workflow::board`, `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::mcp_server`, `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::claude_code`, `cargo test -p mnemo2-app`.
