+++
title = "Sessions are no longer routed per prompt (Laya removed)"
supersedes = "2026-11-03-mnemo1-routes-a-session-s-first-prompt-once-then"
created = "2026-12-03"
evidence = "src/agent/loop_impl.rs set_skip_turn_routing doc."
+++

The first-prompt and per-turn model routing in the agent loop is removed. A session runs on its chosen model, and a manual model choice is simply set. `skip_turn_routing` is a no-op kept for API compatibility. See "DECISION: Pre-prompt per-turn model routing is removed with Laya".
