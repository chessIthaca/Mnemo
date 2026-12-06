+++
title = "Endpoints page warns on an unset context size, refuses 0, and shows the cached-read price as a column"
created = "2026-12-06"
evidence = "SettingsDialog.test.ts 'endpoints page warns about a model without a context size'; endpoint_detail.rs upsert_endpoint_detail_refuses_a_zero_model_context"
+++

Settings > Endpoints (mnemo2/src/components/EndpointsPage.svelte): a model with no max_context on an endpoint with no max_context gets a note under its row naming the kind default Mnemo would assume (openai 128,000, local 32,768, anthropic 200,000, from src/provider/mod.rs Capabilities) as almost always wrong, plus a 'not set' placeholder; an unset value only warns. A context of 0 (model or endpoint) is refused by the page's save() and by Setup::upsert_endpoint_detail (src/headless/setup/endpoint_detail.rs) before anything is written. The cached-read price ($ cached, price.cached_per_1m) is a row column beside $ in and $ out, no longer in the model's ADVANCED panel. Why: a model without max_context silently ran with a 128k window though its real one was 1M, which made a worker abort with 'context stuck over threshold'.
