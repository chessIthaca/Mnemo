# llm-providers: sections edited by plan b3027e90

## Purpose
The Purpose now names the per-model prompt-cache layout of the request tail.

What turns a model call into the event stream the engine consumes, and the provider-specific policy around it: the delta accumulator that rebuilds one message from streamed fragments, the repetition guard, the per-vendor reasoning policy, the per-model prompt-cache rule that decides how the request tail is laid out, the strict-schema normalization, the two vendor adapters' mapping of their wire formats, and the bounded, redacted trace of every request and response. What the Trace tab shows of those records is the llm-trace capability's subject; this capability owns the recorder.

## Purpose
The Purpose now names the per-model prompt-cache layout of the request tail.

How a model call becomes the event stream the engine consumes, plus the provider-specific policy around it: the per-model prompt-cache rule that decides how the request tail is laid out (footer-anchored or append-only), the delta accumulator that rebuilds one message from streamed fragments, the repetition guard, the per-vendor reasoning policy, the strict-schema normalization, the two vendor adapters' mapping of their wire formats, and the bounded, redacted trace of every request and response. What the Trace tab shows of those records is the llm-trace capability's subject; this capability owns the recorder.
