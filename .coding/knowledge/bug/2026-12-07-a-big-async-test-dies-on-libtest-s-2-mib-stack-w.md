+++
title = "a big async test dies on libtest's 2 MiB stack when a struct grows 8 bytes"
created = "2026-12-07"
evidence = "RUST_MIN_STACK=2097152 overflows, 2101248 passes on commit 48094ce8; base 041c8f44 passes at the default; boxed body passes at the default (cargo test -p mnemo-app --features mnemo2 --lib, 1287 passed)."
sources = ["commit:9e57c9b3", "commit:48094ce8", "test:plan_dispatch_and_the_finished_notice_reach_the_external_lead", "file:src-tauri/src/mnemo2/mcp_server.rs:4441"]
commit = "ce7d52509d5245b23e89b12a3b2009f379f6c257"
+++

`mnemo2::mcp_server::tests::plan_dispatch_and_the_finished_notice_reach_the_external_lead` (src-tauri/src/mnemo2/mcp_server.rs) sits within ~4 KiB of libtest's 2 MiB test-thread stack: at 041c8f44 it passed at the default, and after WorkerRecord grew by one `Option<u64>` it died with STATUS_STACK_OVERFLOW deterministically, ~1-2 s in. Measured by bisection: overflow at RUST_MIN_STACK=2097152, pass at 2101248 (2 MiB + 4 KiB). Fix used: box the test body — `Box::pin(async move { .. }).await`, the pattern documented in src-tauri/src/mnemo2/test_budget.rs ("a plain fn that boxes the body... an `async fn` would hold it inline in its own state, which with the debug build's temporaries overflowed the test thread's stack"). Diagnostic recipe: run the single test, if it dies instantly, check RUST_MIN_STACK bisection to tell "size-driven" from "logic bug", and remember any struct field added to WorkerRecord grows every copy embedded in a test's future.

Amended 2026-12-08: It recurred on another test, and the fix is now structural.

`mnemo2::team::tests::agent_watch_tests::handed_back_worker_with_uncommitted_changes_is_not_resumed_on_a_mnemo_model` hit STATUS_STACK_OVERFLOW every time, after unrelated merges grew the lead tool table's future. Boxing the test body did not help: `within_budget` already boxes it (src-tauri/src/mnemo2/test_budget.rs:23-27).

The real cost was per call site. That test calls `TeamRuntime::handle_lead_host_tool_from` four times, and a debug build gives each `.await` site its own stack slot as large as the whole tool-table future.

Fix: `handle_lead_host_tool_from` (src-tauri/src/mnemo2/team/lead_tools.rs) is now a thin wrapper, `Box::pin(self.lead_host_tool_body(..)).await`, and the table lives unchanged in the private `lead_host_tool_body`. Every caller, including the ~60 test call sites, now holds only a pointer. New tool branches go inside `lead_host_tool_body`. If a test calls another large async fn many times, box it inside that function, not in each test.
