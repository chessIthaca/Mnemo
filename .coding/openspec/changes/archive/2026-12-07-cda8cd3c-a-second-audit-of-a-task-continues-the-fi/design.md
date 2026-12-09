## Decisions

- 2026-12-07: spec drift d3 waived: Resolved by a modified delta. The independent-audit requirement now names the follow-up exception: a follow-up audit carries its own earlier report and the delta, still never the implementer's claims. The merged text replaces the quoted sentence at close.
- 2026-12-07: spec drift d1 waived: No conflict. The continued run's floor IS kept in a worker record, the follow-up audit's own record (claude_agent_run_floor on the new record), which is the record of the run being bounded. The earlier audit's record is left alone, as the new requirement says.
- 2026-12-07: spec drift d2 waived: That scenario covers launching an agent, and a continuation launches none. Even so, the continued audit's message is written to the same prompt file (.coding/tmp/agent-prompts/<id>.md) and the continue_agent block points to it, so the prompt-file convention holds.
- 2026-12-07: spec drift d4 waived: No conflict. A follow-up still creates a new audit worker record (kind audit, no plan step, its own tip). Only the Claude Code agent process behind it is reused. "Spawn an audit worker" refers to the worker record in Mnemo's ledger, which every audit gets.

## Interfaces

- 2026-12-07: Step 1 owns AuditDispatch.fresh, WorkerRecord.audit_previous, previous_usable_audit and follow_up_audit_brief_text in audit.rs; step 2 calls them and edits only the agent branch of audit_dispatch_from plus agent_watch.rs. Step 2 is dispatched after step 1 merges.
