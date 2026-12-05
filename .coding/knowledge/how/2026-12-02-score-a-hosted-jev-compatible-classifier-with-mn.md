+++
title = "score a hosted Jev-compatible classifier with mnemo2_route_eval"
created = "2026-12-02"
evidence = "src/memory/classifier.rs tests laya_sends_bearer_when_api_key_set / laya_sends_no_auth_header_without_key / with_api_key_blank_is_none; commit ae099c0e on wt/agent-jevAuth0; manual `--help` and unset/blank-variable error runs."
status = "superseded"
+++

`mnemo2_route_eval` can be pointed at a hosted classifier that serves Laya's `POST /v1/systemone` shape but needs an `Authorization: Bearer` header (TypeSafe's Jev): `cargo run -p mnemo2-app --example mnemo2_route_eval -- --laya-url https://<host> --proven --api-key-env TYPESAFE_API_KEY`. The flag names the ENVIRONMENT VARIABLE, never the key (no flag takes the key itself); the client never prints, logs or stores it. It works in every mode (--proven, --history, --first-prompt, default) because `run()` resolves the key once and chains `LayaClassifier::with_api_key` onto both construction sites. An unset/empty/non-UTF-8 variable is an error naming only the variable. Without the flag the request is unchanged (no header), so a local laya-serve is unaffected. Code: src/memory/classifier.rs (`with_api_key`, `post_systemone`), src-tauri/mnemo2-app/examples/mnemo2_route_eval.rs (`api_key_from_env`).
