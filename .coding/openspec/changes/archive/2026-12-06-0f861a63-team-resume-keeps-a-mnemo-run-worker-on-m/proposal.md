A lead's team_resume keeps a Mnemo-run worker on a Mnemo model of the chosen tier; it hands the worker to a Claude Code agent only when the lead passes claude_agent: true. Escalation and the usage-limit fold-over are unchanged.

Decision (user, 2026-12-06): "Keep its runtime". A Mnemo-run worker resumed by the lead stays a Mnemo worker even on a tier that runs as a Claude Code agent. The hand-off to an agent becomes opt-in on team_resume with a new boolean argument `claude_agent` (default false).

Code today:
- src-tauri/src/mnemo2/team/lead_tools.rs team_resume_tool (~1288) builds ResumeChoice {tier, model, reasoning_effort, keep_changes, host} and calls resume_on_tier(worker_id, ChangeSource::Lead, choice). The tool's description and parameters are at ~179-181.
- src-tauri/src/mnemo2/team/control.rs resume_on_tier (~653): `if let (false, Some(tier)) = (pinned, tier) { hand_to_agent_locked(worker_id, tier, source) }` hands any non-pinned tier resume to the agent. resume_on_tier is called only from team_resume_tool (verify with search). The ResumeChoice struct is defined in the team module (find it with search "struct ResumeChoice").
- hand_to_agent_locked (~784) is also called directly by escalation.rs (~211 the usage-limit fold-over, ~322 the auto escalation). Those paths must keep handing off exactly as today; do not change escalation.rs.
- Audits: audit_handoff_target (control.rs ~753) moves an unreported audit onto an agent on the lead's team_resume (plan c0387e12). That stays as it is. The new opt-in rule applies only to non-audit workers.
- src-tauri/src/mnemo2/team/agent_watch.rs handed_back_recovery (~1984) tells the lead "team_resume (worker_id=..., tier=<a tier that runs as a Claude Code agent>) starts a fresh agent on it". It must now say to pass claude_agent: true.
- mnemo2/plugin/skills/mnemo-lead/SKILL.md lines ~86, ~90 and ~284 describe team_resume onto an agent tier handing off. Update them to the opt-in.

Regression test (write it first; it must fail on today's code): `team_resume_keeps_a_mnemo_worker_on_its_runtime` in src-tauri/src/mnemo2/team/tests/agent_dispatch_tests.rs, built like resume_onto_an_agent_tier_returns_a_claude_agent_block (~252). The external lead is attached, a routine Mnemo worker is dispatched, then team_resume {worker_id, tier:"high"} runs with no claude_agent. Assert: the answer has no claude_agent block; worker.claude_agent is None; worker.tier is "high"; the worker's model is the high tier's Mnemo model. Today it fails because the answer carries the claude_agent block.

Verification: cargo test -p mnemo-app --lib agent_dispatch (and the agent_watch, audit_agent and remote filters); cargo clippy --workspace --all-targets.
