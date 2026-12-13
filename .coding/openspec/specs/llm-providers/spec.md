# LLM providers

## Purpose
How a model call becomes the event stream the engine consumes, plus the provider-specific policy around it: the per-model prompt-cache rule that decides how the request tail is laid out (footer-anchored or append-only), the delta accumulator that rebuilds one message from streamed fragments, the repetition guard, the per-vendor reasoning policy, the strict-schema normalization, the two vendor adapters' mapping of their wire formats, and the bounded, redacted trace of every request and response. What the Trace tab shows of those records is the llm-trace capability's subject; this capability owns the recorder.

## Requirements

### Requirement: A streamed response is rebuilt into exactly the message the provider sent
The delta accumulator SHALL reassemble the streamed fragments into one assistant message: identity fields — the message `role`, a tool call's `id`, `type` and `function.name` — SHALL take the first non-empty value and never concatenate; fragment fields (`content`, `reasoning_content`, `reasoning`, `thought_signature`, `function.arguments`, unknown keys) SHALL concatenate their string values in arrival order; a null or empty-string placeholder SHALL be skipped; tool-call deltas SHALL merge by their stream `index` and be emitted sorted by it, with the streaming-only `index` key dropped; and provider metadata SHALL accumulate per tool call, or per message when it carries no index.

**Why:** Some OpenAI-compatible providers repeat the whole tool-call object on every chunk instead of sending it once. Concatenating those repeats corrupted `type` into `functionfunction…` and `id` into `call_xcall_x…`, and the raw-echo path sends the assembled message back verbatim, so the corruption became a hard HTTP 400 ("Input should be 'function'"). The identity/fragment split is exactly the wire's own distinction: arguments stream in pieces, everything else arrives whole or repeats. Unknown keys have to round-trip because the assembled object is what the next request echoes.

**Decisions:**
- Identity keys are first-wins rather than last-wins, so a partial or truncated repeat late in the stream cannot overwrite the real value (stream.rs:212-241,335-355).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `DeltaAccumulator`/`ToolCallAccumulator` and `merge_delta_into_raw`/`merge_provider_metadata` in `src/provider/stream.rs:26-211,212-385`

#### Scenario: A provider that repeats the whole tool call
- **WHEN** every chunk carries the same `type`, `id` and `function.name` again
- **THEN** the assembled call carries each of them once
- **AND** its argument fragments are still concatenated in order

#### Scenario: Empty placeholders before the content
- **WHEN** the first chunks carry `content: null` or `""`
- **THEN** the assembled content starts with the first real fragment

#### Scenario: A key the accumulator does not know
- **WHEN** a chunk carries a key the accumulator has no rule for
- **THEN** it round-trips into the assembled message unchanged

### Requirement: A runaway repetition is cut instead of billed to the completion cap
The stream SHALL be aborted when the accumulated answer ends in a repeating unit of any byte length up to 200 bytes that spans at least 600 bytes, and the buffer it inspects SHALL stay bounded at 2048 bytes by dropping everything before the inspected suffix.

**Why:** A model stuck in a loop re-emits the same paragraph until the completion cap is reached, and every repetition is billed. The first version of the guard tested a period of exactly the window, which is structurally blind to a loop whose unit length does not divide the window: a 74-byte unit repeating more than 300 times never fired. Scanning every candidate period catches those loops; the bounded buffer keeps the check O(1) instead of growing with the response, and it is safe because the check is purely suffix-based.

**Decisions:**
- Every period `1..=200` is tested, not the window alone (stream.rs:440-471).
- A legitimate 600+ byte run of a repeating unit — a long horizontal rule, wide table separators, twenty identical short lines — is aborted mid-generation; the alternative, unbounded repetition, wastes far more (stream.rs:395-408).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `detect_repetition`, `bound_repetition_buffer` and `REPETITION_WINDOW`/`REPETITION_THRESHOLD`/`REPETITION_BUFFER_CAP` in `src/provider/stream.rs:387-471`, called from both clients' stream loops

#### Scenario: The same block three times
- **WHEN** the answer ends in the same 200-byte block three times in a row
- **THEN** the stream is aborted as repeating

#### Scenario: A unit that does not divide the window
- **WHEN** a 74-byte unit repeats more than 300 times
- **THEN** the stream is aborted as repeating

#### Scenario: An answer too short to repeat
- **WHEN** the accumulated answer is shorter than 600 bytes
- **THEN** the guard does not fire

#### Scenario: Repetition earlier in the answer
- **WHEN** a repeat appears, but not at the end of the accumulated text
- **THEN** the guard does not fire

### Requirement: A provider's reasoning policy decides how much reasoning is echoed, and one vendor's reasoning never reaches another
The request builder SHALL take a provider's reasoning contract from a policy resolved from the endpoint kind and the model id — whether the reasoning field is required, whether the server holds the state and under which key, which wire field carries reasoning, how much history must be echoed, and which request parameters to add — SHALL never parse or rewrite the opaque reasoning payload, and SHALL strip reasoning from the history and mark the turn as stripped when a switch moves to a model of another vendor.

**Why:** Every provider resumes reasoning differently. Gemini needs only a per-call signature, DeepSeek hard-400s unless a `reasoning_content` key sits on the turn that owns the request tail and on older turns that carry tool calls, Claude's thinking blocks carry a signature that must survive, and the Responses API can replay state by id. Branching on provider kind inside the builder made adding a provider a code change and each quirk its own bug; a policy value makes it a registry entry. A cross-vendor switch has to strip, because one vendor's signature is either ignored or rejected by another.

**Decisions:**
- One registry entry per provider (`for_kind_and_model`) is a data change; the builder consults the value instead of branching on kind (policy.rs:5-24,231-243).
- The stateful key describes a capability only: the stateless raw-echo path stays available and passes the same tests (policy.rs:45-47).
- Stripping historical reasoning never removes the keys continuity depends on — the builder re-adds the bare field on a stripped tool-call turn, and keeps signatures when the policy requires them (policy.rs:71-146).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `ProviderPolicy`/`ReasoningRetention`/`Vendor`/`StatefulKey` in `src/provider/policy.rs`; the retention contract and its 400s from bug plans c9b5cbe4 and c6cb69f7

#### Scenario: DeepSeek under context pressure
- **WHEN** a DeepSeek request is near the cache ceiling and older assistant turns carry tool calls
- **THEN** their historical reasoning text may be dropped
- **AND** the `reasoning_content` key survives on every tool-call turn

#### Scenario: Claude
- **WHEN** a Claude conversation is echoed back
- **THEN** no historical reasoning is stripped

#### Scenario: A cross-vendor switch
- **WHEN** a turn switches from Claude to an OpenAI model
- **THEN** the reasoning blocks are stripped from the history
- **AND** the turn records that reasoning was stripped

### Requirement: A strict endpoint gets a schema strict mode accepts, and a non-strict endpoint never sees the flag
A tool schema sent to an endpoint that advertises strict-schema support SHALL be normalized so every object sets `additionalProperties: false` and lists every property in `required`, with each previously optional property widened to admit `null`, recursively through `properties`, `items` and the `anyOf`/`oneOf`/`allOf` branches; the normalization SHALL be idempotent; and the `strict` flag SHALL be omitted entirely from a request whose endpoint does not advertise support.

**Why:** Strict mode constrains decoding to the declared schema, which fixes the malformed calls this repo's forgiving tools suffer from — but only if the schema satisfies strict mode's two demands. The tools accept optional fields on purpose (the `git` tool's interchangeable `message`/`branch`/`action`, `file_edit`'s mutually exclusive addressing modes), so a naive `strict: true` would break the very calls it means to fix. Strict mode governs the wire shape, not the values: an optional property becomes required-but-nullable, and the receiving side maps `null` back to absence. The flag must not leak to litellm or vertex, which reject the field outright.

**Decisions:**
- Optional properties are widened to `type: ["T", "null"]` for simple types and `anyOf: [<original>, {"type": "null"}]` for complex ones, instead of being made required as they are (strict.rs:25-38,48-70).
- Normalization is gated on `supports_strict_schema`, and the request builder defensively drops the flag on an endpoint without it (strict.rs:40-44; openai/request.rs:351-360,936-937).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `normalize_for_strict` in `src/provider/strict.rs`, the `supports_strict_schema` gate in `src/provider/openai/request.rs`, and the `null_to_default` receiving side in `src/tool/mod.rs`

#### Scenario: A schema with optional fields
- **WHEN** a tool whose schema has an optional `message` is sent to a strict-capable endpoint
- **THEN** the wire schema lists `message` in `required`
- **AND** its type admits `null`

#### Scenario: Normalizing twice
- **WHEN** an already normalized schema is normalized again
- **THEN** it is unchanged

#### Scenario: An endpoint without strict support
- **WHEN** the endpoint does not advertise strict support
- **THEN** the request carries no `strict` key at all
- **AND** the schema is sent unnormalized

#### Scenario: A nested object
- **WHEN** a tool's schema nests objects, such as `create_plan`'s `steps[]` items
- **THEN** the nested objects are normalized too

### Requirement: Each vendor adapter maps its wire format onto the same event stream, including tool errors and stop reasons
Each client SHALL translate its own wire protocol into the shared event stream. Anthropic's event-typed messages SHALL produce the usage and cache counts from `message_start`, a tool start from a `tool_use` content block, text/thinking/input-json deltas from the content-block deltas, the stop reason from `message_delta`, and the finish plus usage from `message_stop`; the OpenAI-compatible chat-chunk protocol SHALL produce the same events from `choices[0].delta`, and the Responses protocol SHALL do so from its output items, function-call argument deltas and completion event, including the server's response id. A tool result's failure SHALL ride the wire as the harness's own verdict, never a fixed value; a stop reason SHALL be mapped to the shared reasons and, when none arrives, inferred from the tool calls the stream did carry, so a stream that announced a tool call never ends as a plain stop; an unparseable tool-call input SHALL become an empty object rather than invalid JSON on the echoed history; and a request whose history carries a tool result for a call no longer present SHALL be refused before it is sent.

**Why:** Everything above the clients consumes one event stream, so an adapter is the one place where a vendor's shape becomes behaviour: a stop reason left unmapped ends a tool turn as if the model had finished, a failed tool reported as a success hides the failure from the model, and a tool result whose call was dropped from the history is a 400 the provider explains badly. Each has shipped: a hard-coded success flag made Anthropic tool failures invisible to the model, an SSE event name split across a network chunk lost the tool call it announced, and a thinking block that never received a delta poisoned every later request in the conversation.

**Decisions:**
- No `stop_reason` at all falls back to what the stream carried: `ToolCalls` when any `tool_use` block was seen, `Stop` otherwise (anthropic.rs:790-838).
- A `tool_use` input that never parses becomes `{}`, so the loop's own malformed-arguments handling reports it instead of the provider rejecting the echoed history (anthropic.rs:805-822).
- A thinking block that received no delta is dropped from the echoed message; an empty thinking block was a deterministic 400 on the next request (anthropic.rs:796-822, bug plan bd5eb19d).
- SSE parsing keeps the incomplete trailing line and the pending event name across chunks, so a chunk boundary cannot split an event (anthropic.rs:907-915,1125-1145).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `parse_sse_event`/`parse_sse_buffer` and the stop-reason fallback in `src/provider/anthropic.rs:622-905,1125-1145`, `src/provider/openai/sse.rs` and `src/provider/openai/stream.rs` for the chat-chunk and Responses protocols, and the dangling-id refusal in `src/provider/openai/request.rs:1368`

#### Scenario: A tool-use stop reason
- **WHEN** the stream's `message_delta` carries `stop_reason: "tool_use"`
- **THEN** the turn finishes as a tool-call turn

#### Scenario: A stream cut before the stop reason
- **WHEN** the stream ends after announcing a `tool_use` block but no stop reason arrived
- **THEN** the turn finishes as a tool-call turn, not as a plain stop

#### Scenario: A failed tool result
- **WHEN** the harness marks a tool result as failed
- **THEN** the tool result block sent to Anthropic carries `is_error: true`
- **AND** a successful one carries `false`

#### Scenario: A tool result whose call is gone
- **WHEN** the history holds a tool result for a call no longer in the preceding assistant turn
- **THEN** the request is refused before it is sent

#### Scenario: A provider error event
- **WHEN** the stream carries a provider error
- **THEN** it surfaces as a provider error for the turn
- **AND** the raw text is kept when no message can be parsed from it

### Requirement: Every provider request and response is traced, bounded, redacted, and survives a rotation
Every request a client sends SHALL be recordable with the exact request body, the raw response, its parsed usage, finish reason, status, timing and error; the in-memory log SHALL be a ring of at most 32 records with a per-response byte cap and a total payload budget that evicts the oldest payload first, and an oversized request body SHALL be truncated with a structure-preserving marker; a failed request SHALL be mirrored to `.coding/logs/traces.jsonl` with secrets redacted even when file logging is off; a cancelled request SHALL be recorded as cancelled in the always-on `.coding/logs/cancels.jsonl`; and every terminal record SHALL be appended once to `.coding/logs/traces-history.jsonl`, which is rotated and never rewritten.

**Why:** A provider rejection is diagnosed from its exact request body, which the error message cannot reconstruct. Keeping every body forever is both a privacy problem and an unbounded one, so the log is a bounded in-memory ring with file mirroring off by default — the one exception being a failed request, whose body is the reason it exists. A cancelled request is neither a success nor a failure, so it would be classified as noise; its own always-on file keeps an interrupt diagnosable after the ring rotated. Appending each terminal record to the history at the transition is what keeps a busy turn's rotation from erasing the one record worth reading.

**Decisions:**
- File logging is off by default because it writes potentially sensitive bodies in plaintext, and a failed request is force-mirrored anyway (trace.rs:29-33).
- Terminal records are appended once under the records lock, at the transition, so a ring rotation cannot erase them (trace.rs:49-58).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `TraceRing`/`TraceRecord` with `MAX_RECORDS`/`TRACE_BUDGET_BYTES`/`TRACE_HISTORY_MAX_BYTES` and the redaction helpers in `src/provider/trace.rs:1-90`; the reader's view is llm-trace's

#### Scenario: The ring is full
- **WHEN** a 33rd record arrives
- **THEN** the oldest record is evicted

#### Scenario: A failed request with logging off
- **WHEN** a request fails while file logging is off
- **THEN** it still lands in `traces.jsonl`
- **AND** secrets in its body are redacted

#### Scenario: A cancelled request
- **WHEN** a request is cancelled
- **THEN** it is classified as cancelled and appended to `cancels.jsonl`
- **AND** it is not reported as a provider error

#### Scenario: The history file grows
- **WHEN** the history file passes its size limit
- **THEN** it is rotated and the newest four archives are kept

### Requirement: A model's prompt-cache rule decides how the request tail is laid out
Each provider policy SHALL declare its prompt-cache reuse rule. For a last-message-anchor model the request SHALL end with the volatile tail and then the constant context footer, both removed after the request. For a prefix-extension model each request SHALL begin with the whole previous request of the same conversation: a volatile tail already sent SHALL stay at its position, a new tail SHALL be appended only when its text changed, no context footer SHALL be sent, and the pins SHALL be dropped when the history no longer matches where they were placed. In both layouts the stored conversation SHALL never contain the tail or the footer.

**Why:** Provider caches follow different reuse rules. DeepSeek reuses a prefix only when the last message is byte-identical to the previous request's, which the trailing footer guarantees. ergo on Ollama reuses a cached request only when the next request starts with all of it, so the moving tail made every turn a full miss (1 hit in 256 requests, 17.1M tokens re-billed). A single global layout can't satisfy both, so the rule is data on the per-model policy.

**Decisions:**
- The rule is a field on ProviderPolicy, chosen per model id, not a config option; ergo is the only prefix-extension model so far.
- Sending the tail as a user message or folding it into the last message was measured and does not help ergo (0 cached): position, not role, is what matters.
- Pinned tails are request scaffolding kept in memory, so exports and resumed conversations are unchanged.

**History:**
- 2026-12-05 · added · plan b3027e90 "Prompt-cache layout per model: append-only requests for prefix-extension caches (ergo)" · per-model cache layout; append-only requests for prefix-extension caches · [change](../../changes/archive/2026-12-05-b3027e90-prompt-cache-layout-per-model-append-only/)

#### Scenario: An unchanged tail keeps requests append-only
- **WHEN** an ergo conversation makes three requests with the same volatile tail
- **THEN** each request is an exact prefix of the next
- **AND** no request contains the context footer

#### Scenario: A changed tail is appended
- **WHEN** the volatile tail text changes between two ergo requests
- **THEN** the earlier request is still an exact prefix of the later one
- **AND** the later request ends with the new tail

#### Scenario: DeepSeek keeps its layout
- **WHEN** a deepseek conversation makes a request
- **THEN** the request ends with the volatile tail and then the context footer, as before

### Requirement: The tools-plus-effort 400 fallback sends the off-wire encoding
When the chat-completions endpoint rejects a request because function tools are combined with a reasoning_effort, the client's fallback retry SHALL resend with the model's off-wire encoding (`reasoning_effort_off_wire` when configured, else the built-in policy value, else the literal `"none"`) instead of omitting the field, and other 400 shapes SHALL keep the existing omit-effort fallback.

**Why:** The live astra incident showed omitting the field does not heal this 400 — the model defaults back to reasoning server-side — so the fallback loop exhausts and the turn dies; OpenAI's own error names the 'none' value as the remedy on chat/completions.

**History:**
- 2026-12-13 · added · plan 3a544e12 "Wire use_responses_api through endpoint config so OpenAI reasoning models work in workers" · Retry with the off-wire encoding instead of an omitted field on the tools-plus-effort 400. · [change](../../changes/archive/2026-12-13-3a544e12-wire-use-responses-api-through-endpoint-c/)

#### Scenario: The astra 400 self-heals
- **WHEN** a stub chat-completions 400 names function tools with reasoning_effort as gpt-6.3-astra does
- **THEN** the retried request body carries reasoning_effort "none" (or the configured off-wire value)
- **AND** the retry uses the same tools unchanged

#### Scenario: Other 400s keep the omit fallback
- **WHEN** a 400 does not name the tools-plus-effort pair
- **THEN** the existing omit-effort fallback retry applies unchanged

## History

- 2026-12-05 · plan b3027e90 "Prompt-cache layout per model: append-only requests for prefix-extension caches (ergo)" · added "A model's prompt-cache rule decides how the request tail is laid out" — per-model cache layout; append-only requests for prefix-extension caches; Purpose: The Purpose now names the per-model prompt-cache layout of the request tail.; Purpose: The Purpose now names the per-model prompt-cache layout of the request tail. · [change](../../changes/archive/2026-12-05-b3027e90-prompt-cache-layout-per-model-append-only/)
- 2026-12-13 · plan 3a544e12 "Wire use_responses_api through endpoint config so OpenAI reasoning models work in workers" · added "The tools-plus-effort 400 fallback sends the off-wire encoding" — Retry with the off-wire encoding instead of an omitted field on the tools-plus-effort 400. · [change](../../changes/archive/2026-12-13-3a544e12-wire-use-responses-api-through-endpoint-c/)
