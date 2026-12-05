## ADDED Requirements

### Requirement: A model's prompt-cache rule decides how the request tail is laid out
Each provider policy SHALL declare its prompt-cache reuse rule. For a last-message-anchor model the request SHALL end with the volatile tail and then the constant context footer, both removed after the request. For a prefix-extension model each request SHALL begin with the whole previous request of the same conversation: a volatile tail already sent SHALL stay at its position, a new tail SHALL be appended only when its text changed, no context footer SHALL be sent, and the pins SHALL be dropped when the history no longer matches where they were placed. In both layouts the stored conversation SHALL never contain the tail or the footer.

**Why:** Provider caches follow different reuse rules. DeepSeek reuses a prefix only when the last message is byte-identical to the previous request's, which the trailing footer guarantees. ergo on Ollama reuses a cached request only when the next request starts with all of it, so the moving tail made every turn a full miss (1 hit in 256 requests, 17.1M tokens re-billed). A single global layout can't satisfy both, so the rule is data on the per-model policy.

**Decisions:**
- The rule is a field on ProviderPolicy, chosen per model id, not a config option; ergo is the only prefix-extension model so far.
- Sending the tail as a user message or folding it into the last message was measured and does not help ergo (0 cached): position, not role, is what matters.
- Pinned tails are request scaffolding kept in memory, so exports and resumed conversations are unchanged.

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

