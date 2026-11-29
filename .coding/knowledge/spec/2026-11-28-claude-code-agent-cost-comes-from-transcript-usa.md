+++
title = "Claude Code agent cost comes from transcript usage deduped by message.id and a built-in price table"
created = "2026-11-28"
evidence = "plan 25feccaf; tests usage_sums_split_by_kind_and_dedupe_by_message_id, one_hour_cache_writes_pay_their_own_rate"
+++

Claude Code agent transcripts (agent-<id>.jsonl) write one line per content block, and lines of the same assistant message repeat message.id and an identical usage block. Summing usage per line over-counts, so dedupe by message.id: repeats are consecutive among assistant lines. usage.cache_creation splits writes into ephemeral_5m and ephemeral_1h; 1h writes cost 2x base input, 5m writes 1.25x, and cache reads 0.1x. Mnemo prices agents with a built-in Claude table in src-tauri/src/mnemo2/pricing.rs (builtin_claude_price, sourced from platform.claude.com/docs/en/about-claude/pricing, 2026-11-28). A user [[pricing]] row overrides it. An unpriced model gives a null cost with a note, never $0. Agent spend is stored as agent_cost_micros next to the Mnemo-session cost_micros, and total_cost_micros sums them.
