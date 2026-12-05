+++
title = "trailing system messages make every ergo turn a full prompt-cache miss"
created = "2026-12-05"
evidence = "scripts/probe-ollama-cache.mjs --pair run on 2026-12-05 against the ergoSweepTest01 traces; FactoryGame trace-index per-model cache totals."
+++

Symptom: Ollama's ergo model reported cached 0 on nearly every Mnemo worker request (FactoryGame: 17.1M prompt tokens over 256 requests, 1 hit), while deepseek and glm on the same endpoint and build cached 87-94%.
Root cause: Mnemo ends each request with two `system` messages (the recalled-memories note and the "<context footer — cache-stable sentinel>"), and each new turn is inserted before them. ergo's chat template treats system messages after the conversation in a way that changes the start of the rendered prompt, so nothing matches, even though the message list is byte-identical up to those two messages. deepseek's cache tolerates the layout.
Proof: `node scripts/probe-ollama-cache.mjs --pair --stream` replays two real consecutive requests from one worker. As sent, the next turn cached 0 of 19,672 tokens; with the trailing system messages removed, it cached 15,440 of 19,604. Removing the assistant `reasoning` fields changed nothing. Ollama caches ergo fine otherwise: repeats, growing prompts and a 2-minute-old cache all hit.
Fix (not done yet): don't send recalled memories or the footer as trailing system messages. Send them as a trailing user message or fold them into the last message, at least for models whose template reorders system messages. Verify with the --pair probe before shipping.
