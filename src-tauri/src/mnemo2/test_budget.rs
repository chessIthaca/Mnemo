//! The 10-second budget for team and runtime tests (plan f8088ffd step 24).
//!
//! Every non-ignored test in `team/**` and `runtime/**` wraps its body in
//! [`within_budget`] (async) or [`within_budget_sync`] (plain `#[test]`).
//! The budget counts REAL time, so a `start_paused` test whose tokio clock
//! auto-advances is still measured by the wall clock. The policy test below
//! names every test that lacks the wrapper.

use std::future::Future;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

/// The longest a team or runtime test may take in the parallel run.
pub(crate) const TEST_BUDGET: Duration = Duration::from_secs(10);

/// Run `fut`, panicking with "<name> exceeded the 10 s test budget" once it
/// has taken longer than [`TEST_BUDGET`] of real time.
///
/// Used as `within_budget(name, async move { .. }).await`. A plain `fn` that
/// boxes the body before returning, not an `async fn`: a test body is a large
/// future, and an `async fn` would hold it inline in its own state, which with
/// the debug build's temporaries overflowed the test thread's stack.
pub(crate) fn within_budget<F: Future>(name: &str, fut: F) -> impl Future<Output = F::Output> {
    let fut = Box::pin(fut);
    let name = name.to_string();
    async move { within(TEST_BUDGET, &name, fut).await }
}

/// Run `f` on its own thread, panicking with "<name> exceeded the 10 s test
/// budget" once it has taken longer than [`TEST_BUDGET`] of real time. The
/// caller never waits past the budget, even when `f` never returns.
pub(crate) fn within_budget_sync<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    within_sync(TEST_BUDGET, name, f)
}

fn exceeded(name: &str, budget: Duration) -> String {
    format!("{name} exceeded the {} s test budget", budget.as_secs())
}

async fn within<F: Future>(budget: Duration, name: &str, fut: F) -> F::Output {
    // A std thread keeps the real clock: tokio's clock may be paused and
    // auto-advancing. Dropping `done` (on return or unwind) ends the thread.
    let (fire, fired) = tokio::sync::oneshot::channel::<()>();
    let (done, finished) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(budget) {
            let _ = fire.send(());
        }
    });
    let mut fut = std::pin::pin!(fut);
    let output = tokio::select! {
        biased;
        output = &mut fut => output,
        Ok(()) = fired => panic!("{}", exceeded(name, budget)),
    };
    drop(done);
    output
}

fn within_sync<T: Send + 'static>(
    budget: Duration,
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (send, receive) = mpsc::channel();
    let runner = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let _ = send.send(f());
        })
        .expect("start the test thread");
    match receive.recv_timeout(budget) {
        Ok(value) => {
            let _ = runner.join();
            value
        }
        Err(RecvTimeoutError::Timeout) => panic!("{}", exceeded(name, budget)),
        Err(RecvTimeoutError::Disconnected) => match runner.join() {
            Err(payload) => std::panic::resume_unwind(payload),
            Ok(()) => unreachable!("the test thread ended without a result"),
        },
    }
}

/// One test function found by [`scan_tests`].
#[derive(Debug)]
struct ScannedTest {
    name: String,
    line: usize,
    ignored: bool,
    exempt: bool,
    wrapped: bool,
}

/// The test functions in `source`: line-based, which is enough for the
/// suites' formatting (attributes on their own lines, then the `fn`).
fn scan_tests(source: &str) -> Vec<ScannedTest> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let trimmed = lines[index].trim();
        let is_test = trimmed == "#[test]" || trimmed.starts_with("#[tokio::test");
        if !is_test {
            index += 1;
            continue;
        }
        // The attribute block runs from the first `#[` line above to the `fn`.
        let mut first = index;
        while first > 0 && lines[first - 1].trim().starts_with("#[") {
            first -= 1;
        }
        let exempt = first > 0 && lines[first - 1].trim().starts_with("// test-budget: exempt ");
        let mut ignored = false;
        let mut cursor = first;
        while cursor < lines.len() && !lines[cursor].contains("fn ") {
            ignored |= lines[cursor].trim().starts_with("#[ignore");
            cursor += 1;
        }
        let Some(fn_line) = lines.get(cursor) else {
            break;
        };
        let after_fn = fn_line.split("fn ").nth(1).unwrap_or_default();
        let name: String = after_fn
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        // The body starts after the first `{` from the `fn` line on.
        let rest = lines[cursor..].join("\n");
        let body = rest.split_once('{').map(|(_, body)| body).unwrap_or_default();
        let body = body.trim_start();
        let wrapped = [
            "within_budget(\"",
            "within_budget_sync(\"",
            "crate::mnemo2::test_budget::within_budget(\"",
            "crate::mnemo2::test_budget::within_budget_sync(\"",
        ]
        .iter()
        .any(|prefix| {
            body.strip_prefix(prefix)
                .is_some_and(|tail| tail.starts_with(&format!("{name}\"")))
        });
        found.push(ScannedTest {
            name,
            line: cursor + 1,
            ignored,
            exempt,
            wrapped,
        });
        index = cursor + 1;
    }
    found
}

fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_team_and_runtime_test_runs_within_the_budget() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mnemo2");
    let mut files = Vec::new();
    rust_files(&base.join("team"), &mut files);
    rust_files(&base.join("runtime"), &mut files);
    let mut missing = Vec::new();
    let mut exemptions = 0;
    let mut checked = 0;
    for file in &files {
        let source = std::fs::read_to_string(file).expect("read the test file");
        for test in scan_tests(&source) {
            if test.ignored {
                continue;
            }
            checked += 1;
            if test.exempt {
                exemptions += 1;
            } else if !test.wrapped {
                let shown = file.strip_prefix(&base).unwrap_or(file);
                missing.push(format!("{}:{} {}", shown.display(), test.line, test.name));
            }
        }
    }
    println!("test budget: {checked} tests checked, {exemptions} exemptions");
    assert!(checked > 0, "the scan found no tests under {}", base.display());
    assert!(
        missing.is_empty(),
        "{} tests do not wrap their body in within_budget/within_budget_sync:\n{}",
        missing.len(),
        missing.join("\n")
    );
}

#[test]
fn the_scan_sees_wrappers_ignores_and_exemptions() {
    let source = r#"
#[tokio::test]
async fn wrapped() {
    within_budget("wrapped", async move {}).await;
}

#[test]
fn bare() {
    assert!(true);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier"]
async fn ignored() {}

// test-budget: exempt it measures the budget itself
#[test]
fn exempt() {}

#[test]
fn wrong_name() {
    crate::mnemo2::test_budget::within_budget_sync("other", || {});
}
"#;
    let tests = scan_tests(source);
    let summary: Vec<_> = tests
        .iter()
        .map(|t| (t.name.as_str(), t.wrapped, t.ignored, t.exempt))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("wrapped", true, false, false),
            ("bare", false, false, false),
            ("ignored", false, true, false),
            ("exempt", false, false, true),
            ("wrong_name", false, false, false),
        ]
    );
}

#[tokio::test]
async fn a_fast_future_returns_its_output() {
    assert_eq!(within(Duration::from_secs(5), "fast", async { 7 }).await, 7);
}

#[tokio::test]
async fn a_slow_future_panics_naming_the_test() {
    let slow = tokio::spawn(within(Duration::from_millis(50), "slow", async {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }));
    let panic = slow.await.expect_err("the budget panics").into_panic();
    let message = panic.downcast_ref::<String>().expect("a formatted message");
    assert_eq!(message, "slow exceeded the 0 s test budget");
}

#[tokio::test(start_paused = true)]
async fn the_budget_counts_real_time_under_a_paused_clock() {
    // An hour of auto-advanced tokio time takes no real time: no panic.
    within(Duration::from_secs(5), "paused", async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    })
    .await;
}

#[test]
fn a_sync_body_returns_its_value_and_a_hung_one_panics() {
    assert_eq!(within_sync(Duration::from_secs(5), "fast", || 3), 3);
    let hung = std::panic::catch_unwind(|| {
        within_sync::<()>(Duration::from_millis(50), "hung", || loop {
            std::thread::sleep(Duration::from_secs(1));
        })
    });
    let panic = hung.expect_err("the budget panics");
    let message = panic.downcast_ref::<String>().expect("a formatted message");
    assert_eq!(message, "hung exceeded the 0 s test budget");
}

#[test]
fn a_sync_body_panic_keeps_its_message() {
    let failed = std::panic::catch_unwind(|| {
        within_sync::<()>(Duration::from_secs(5), "failing", || {
            panic!("the assertion message");
        })
    });
    let panic = failed.expect_err("the body's panic propagates");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"the assertion message"));
}
