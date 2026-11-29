+++
title = "mnemo2-app http test races on a recycled ephemeral port"
created = "2026-11-27"
evidence = "Full `cargo llvm-cov --workspace --no-fail-fast` run at 0bb3eaaa: 1 failure, that test; alone via `cargo llvm-cov --no-report -p mnemo2-app --bin mnemo2-mcp -- a_refused_connection_is_a_connect_error` -> ok, twice."
+++

`http::tests::a_refused_connection_is_a_connect_error` (src-tauri/mnemo2-app/src/mnemo2_mcp/http.rs) is flaky under a full parallel suite: it takes a port from `testutil::closed_port()` (binds :0, drops the listener) and expects ECONNREFUSED, but Windows hands the ephemeral port straight back out, so another test's FakeServer can be listening there — observed failure `bad response (unexpected status line "POST /health HTTP/1.1")` (the client read its own request back). Passes alone (2.05 s) and on rerun. Any test using `testutil::closed_port` (also header_values_cannot_inject_lines) shares the exposure; a fix needs a held-open reservation or a retry on a non-connect error. Not fixed — recorded for the test-quality review of mnemo2-app.
