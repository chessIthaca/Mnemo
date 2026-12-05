+++
title = "src/agent/route_question.rs holds the four routing labels and strike helpers, no question"
supersedes = "2026-11-03-mnemo1-and-mnemo2-share-one-laya-routing-questio"
created = "2026-12-03"
evidence = "Test ladder_order_is_trivial_to_hard in src/agent/route_question.rs."
+++

route_question.rs no longer builds a classifier question: route_question, fold_target, ROUTE_INSTRUCTIONS, DESCRIBE_* and DEFAULT_MIN_CONFIDENCE_* are gone. It keeps:
- LABEL_TRIVIAL/ROUTINE/INVOLVED/HARD, which are wire values in dispatch_routing.jsonl;
- LABEL_LADDER (the order array) and OfferedLabels;
- tier_for_label, label_for_tier and label_above;
- Strikes, call_signature and is_steering_redirect.
src-tauri reaches it through the crate root (`mnemo::route_question`).
