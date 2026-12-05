## Decisions

- 2026-12-02: added step 4 (Integration check) because steps 2 and 1 ran in parallel

## Interfaces

- 2026-12-02: Step 1 owns all Rust files; step 2 owns mnemo2/src. Wire contract: `laya_status` adds `backend` ("managed"|"hosted"), `hosted_url` (string|null), `hosted_key_set` (bool); commands `save_laya_hosted(url: Option<String>, api_key: Option<String>)` and `laya_test_hosted(url: String, api_key: Option<String>) -> { ok: bool, error: Option<String> }`.
- 2026-12-02: Depends on plan d4d7605c step 7: `LayaClassifier::with_api_key(Option<String>) -> Self` in src/memory/classifier.rs.
