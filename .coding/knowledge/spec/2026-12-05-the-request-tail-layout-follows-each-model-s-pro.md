+++
title = "the request tail layout follows each model's prompt-cache reuse rule (CacheReuse)"
created = "2026-12-05"
evidence = "Tests prefix_extension_keeps_every_pin_across_later_requests, prefix_extension_requests_extend_the_previous_request, last_message_anchor_layout_is_unchanged, two_pins_validate_in_request_coordinates; probe pair replay: as sent 0 cached, exact prefix 15,440 of 19,604."
+++

ProviderPolicy.cache_reuse (src/provider/policy.rs) picks the layout used by turn.rs::install_system_messages.
- LastMessageAnchor (every model except ergo): the volatile tail plus CONTEXT_FOOTER go last. DeepSeek reuses its cache only when the last message is byte-identical.
- PrefixExtension (any model id containing "ergo"): no footer. Every tail already sent stays pinned at the request index where it was first sent, and a changed tail is appended at the end. Ollama-served ergo reuses its cache only when the new request starts with the ENTIRE previous one.
Pins (TailPins on SessionState) live in memory only and are never persisted.
- They hold request-coordinate positions: pin i lands before history index position-i, and its predecessor is history[position-1-i] or the previous pin.
- pins_fit_history drops them all on a rewritten predecessor, a shorter history, or a model change.
RequestScaffolding removes the installed messages by index after each request, so the conversation is unchanged. Exports use scaffolding.history().
For a new model with a prefix-extension cache, add its match in for_kind_and_model. Verify any provider with scripts/probe-ollama-cache.mjs (--pair, --diff, --stream).
