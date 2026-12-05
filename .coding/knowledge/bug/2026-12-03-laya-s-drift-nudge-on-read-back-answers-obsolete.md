+++
title = "Laya's drift nudge on read-back answers (obsolete: the drift nudge is removed)"
supersedes = "c8ca85c6"
created = "2026-12-03"
evidence = "src-tauri/src/mnemo2/team/nudge.rs has no drift text; test nudges_off_disables_strike_and_review_nudges."
+++

Obsolete. The dispatch drift check (spawn_drift_check, drift_text) is removed with Laya, so lead messages, read-back answers and fix prompts are never classified. Escalation nudges ("Routing nudge: ...") come only from review rounds, route-fix rounds, audits and strike streaks. See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
