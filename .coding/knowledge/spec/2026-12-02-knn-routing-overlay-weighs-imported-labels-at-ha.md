+++
title = "kNN routing overlay weighs imported labels at half and never lets them warm a cold log"
created = "2026-12-02"
evidence = "route_knn.rs tests imported_label_votes_at_half_weight, real_label_supersedes_import_for_same_text, imports_do_not_count_toward_min_rows; laya_learnings tests for plan-sourced travel."
+++

The kNN routing overlay (src/agent/route_knn.rs) indexes `label_import` rows from dispatch_routing.jsonl next to real labels (outcome, lead_reroute, user_reroute, lead_override).
- Weights: real 1.0, import 0.5. Vote share = winner weight / total weight of the K nearest; ties go to the cheaper tier. `RouteKnnVote.imported_votes` counts imported neighbours.
- Real beats imported: an import whose case_id (text_sha256 of its text, always recomputed) matches a really-labelled text is not indexed, and is withdrawn when a real label arrives later. Shared texts stay owned until their last real-labelled worker leaves. Among imports for one case the later row wins.
- min_rows (30) counts real labelled workers only (`real_label_count`), so imports alone never switch the overlay on.
- `classify_excluding(text, offered, min_rows, exclude_text_sha)` is the leave-one-out eval query; it may wait for a build, `classify` never does.
- Escalate, custom and unknown tiers are never indexed.
- Travel: only imports with source_ref `plan:<plan_id>#<step>` for the project's own plans go into .coding/laya/dispatch_routing.jsonl; route: and synthetic imports stay machine-local.
- Accepted rare-path drift: after a transient embed failure, or when a text whose import was withdrawn is freed, the incremental index can differ from a fresh rebuild until restart.
