## ADDED Requirements

### Requirement: The Responses API switch resolves per model
The endpoint configuration SHALL expose `use_responses_api` as an endpoint-level setting with a per-model override, resolved by an accessor where the model's value wins over the endpoint's and the default is `false`; the provider client factory SHALL construct OpenAI-kind clients with the resolved value in place of the hardcoded `false`.

**Why:** The provider fully implements the OpenAI Responses API but the flag was hardcoded false at every client construction site, so no configuration could reach it — reasoning models (gpt-6.3-astra) cannot run worker requests on chat/completions, which rejects function tools combined with reasoning_effort.

#### Scenario: A model override wins
- **WHEN** an endpoint sets use_responses_api true and one of its models sets it false
- **THEN** use_responses_api_for returns false for that model and true for the endpoint's other models

#### Scenario: The factory follows the flag
- **WHEN** a client is built for an endpoint whose use_responses_api is true
- **THEN** the constructed OpenAiClientConfig carries use_responses_api true and its requests go to the Responses API

