+++
title = "Laya offline after a rebuild dropped dispatches to routine (obsolete: Laya removed)"
supersedes = "e3b47bb3"
created = "2026-12-03"
evidence = "Tests auto_tier_falls_back_without_knn and auto_tier_uses_knn_when_it_clears (src-tauri/src/mnemo2/team/tests.rs)."
+++

Obsolete. Dispatch routing no longer depends on a classifier server, so a rebuild cannot make it go "offline". An explicit tier runs as given. Tier auto uses the in-process kNN hint, else fallback_tier (high for review_risk high or bug_fixing), and the dispatch result says which. See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
