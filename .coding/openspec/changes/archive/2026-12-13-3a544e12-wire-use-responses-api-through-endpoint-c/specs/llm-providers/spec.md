## ADDED Requirements

### Requirement: The tools-plus-effort 400 fallback sends the off-wire encoding
When the chat-completions endpoint rejects a request because function tools are combined with a reasoning_effort, the client's fallback retry SHALL resend with the model's off-wire encoding (`reasoning_effort_off_wire` when configured, else the built-in policy value, else the literal `"none"`) instead of omitting the field, and other 400 shapes SHALL keep the existing omit-effort fallback.

**Why:** The live astra incident showed omitting the field does not heal this 400 — the model defaults back to reasoning server-side — so the fallback loop exhausts and the turn dies; OpenAI's own error names the 'none' value as the remedy on chat/completions.

#### Scenario: The astra 400 self-heals
- **WHEN** a stub chat-completions 400 names function tools with reasoning_effort as gpt-6.3-astra does
- **THEN** the retried request body carries reasoning_effort "none" (or the configured off-wire value)
- **AND** the retry uses the same tools unchanged

#### Scenario: Other 400s keep the omit fallback
- **WHEN** a 400 does not name the tools-plus-effort pair
- **THEN** the existing omit-effort fallback retry applies unchanged

