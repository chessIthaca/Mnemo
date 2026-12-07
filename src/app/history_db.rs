// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Read-only SQL over Mnemo's own history (plan 909d1e63).
//!
//! The lead's `history_query` tool answers questions about Mnemo's own
//! behaviour — the slowest model calls on a plan, which check fails most
//! often, which tier needs the most review rounds, findings by category — with
//! one SQL statement instead of reading multi-megabyte JSON logs by hand.
//! Research on agent memory ("The bitter lesson for agent memory",
//! hatchery.build, 2026-12-02) found that letting an agent run read-only SQL
//! over a lossless event log beats curated summaries for recall, and that the
//! gain grows with model strength.
//!
//! [`HistoryDb::load`] builds the whole database **in memory** from the
//! project's files on every call: nothing is written to disk and the sources
//! are only read. The plan allowed a 30-second cache; measuring 0.3 s to load
//! this repository's 7.5 k model calls, 1.5 k routing rows and 1.1 k plan files
//! in a debug build settled it — a rebuild per call is simpler and the answer
//! always reflects the logs as they are now.
//!
//! | table | source |
//! |-------|--------|
//! | `llm_requests` | `.coding/logs/trace-index.jsonl` |
//! | `routing_events` | `.coding/laya/dispatch_routing.jsonl` |
//! | `findings` | `.coding/reviews/findings.jsonl` |
//! | `workers` | `.coding/mnemo2/team.json` (the live ledger) |
//! | `checks` | those same workers' `checks` arrays |
//! | `plans` | `.coding/plans/board.json`, plus each plan file's title and kind |
//! | `backlog` | `.coding/backlog.jsonl` |
//!
//! Every table carries a `raw TEXT` column holding the source JSON, so
//! `json_extract(raw, '$.x')` reaches any field that is not promoted to a
//! column. A missing file gives an empty table; a malformed line is skipped
//! and counted, and both [`HistoryDb::describe`] and [`HistoryDb::query`]
//! report how many were skipped per table.
//!
//! [`HistoryDb::query`] accepts exactly one statement that starts (after
//! whitespace and comments) with `SELECT` or `WITH`; everything else is
//! refused. The connection runs with `PRAGMA query_only = ON` from the moment
//! the tables are filled, so even a statement that slipped past the check
//! cannot write. A query is stopped after [`HISTORY_QUERY_TIMEOUT`], returns at
//! most [`HISTORY_ROW_CAP`] rows and cuts a cell to [`HISTORY_CELL_CAP`]
//! characters, saying when it cut.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::types::Value as SqlValue;
use rusqlite::{params_from_iter, Connection, ErrorCode};
use serde_json::Value as Json;

/// The most rows [`HistoryDb::query`] returns.
pub const HISTORY_ROW_CAP: usize = 200;

/// The most characters [`HistoryDb::query`] returns per cell.
pub const HISTORY_CELL_CAP: usize = 300;

/// How long one query may run before [`HistoryDb::query`] stops it.
pub const HISTORY_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// The refusal for anything that is not exactly one read-only statement.
const ONE_READ_ONLY_STATEMENT: &str = "history_query runs one read-only SELECT or WITH statement";

/// Characters of one cell in [`HistoryDb::describe`]'s sample rows.
const SAMPLE_CELL_CHARS: usize = 120;

/// Characters of one sample row line in [`HistoryDb::describe`].
const SAMPLE_LINE_CHARS: usize = 900;

/// The example query [`HistoryDb::describe`] ends with.
const EXAMPLE_QUERY: &str = "SELECT agent_name, count(*), sum(prompt_tokens) FROM llm_requests GROUP BY 1 ORDER BY 3 DESC LIMIT 10";

/// Where a promoted column's value comes from in the source JSON.
#[derive(Clone, Copy)]
enum Src {
    /// A top-level key of the source object.
    Top(&'static str),
    /// A key of a nested object (`usage.prompt`, `attribution.plan_id`).
    Nested(&'static str, &'static str),
    /// A key of the parent object (a check row's `worker_id`).
    Parent(&'static str),
    /// The first line of the source object's `text` field.
    FirstLine(&'static str),
    /// The plan file's `# Plan:` title, found by the object's `id`.
    PlanTitle,
    /// The line after the plan file's `## Kind` heading.
    PlanKind,
}

/// `llm_requests` — one row per model call in `.coding/logs/trace-index.jsonl`.
const LLM_REQUESTS: &[(&str, Src)] = &[
    ("id", Src::Top("id")),
    ("ts_ms", Src::Top("ts_ms")),
    ("model", Src::Top("model")),
    ("provider", Src::Top("provider")),
    ("http_status", Src::Top("http_status")),
    ("prompt_tokens", Src::Nested("usage", "prompt")),
    ("completion_tokens", Src::Nested("usage", "completion")),
    ("reasoning_tokens", Src::Nested("usage", "reasoning")),
    ("cached_tokens", Src::Nested("usage", "cached")),
    ("finish_reason", Src::Top("finish_reason")),
    ("is_complete", Src::Top("is_complete")),
    ("ttft_ms", Src::Top("ttft_ms")),
    ("generation_ms", Src::Top("generation_ms")),
    ("server_ms", Src::Top("server_ms")),
    ("connect_ms", Src::Top("connect_ms")),
    ("stall_ms", Src::Top("stall_ms")),
    ("backoff_ms", Src::Top("backoff_ms")),
    ("error", Src::Top("error")),
    ("cancelled", Src::Top("cancelled")),
    ("run_id", Src::Top("run_id")),
    ("actor_kind", Src::Nested("attribution", "actor_kind")),
    ("agent_name", Src::Nested("attribution", "agent_name")),
    ("worker_id", Src::Nested("attribution", "worker_id")),
    ("plan_id", Src::Nested("attribution", "plan_id")),
    ("plan_step", Src::Nested("attribution", "plan_step")),
    ("purpose", Src::Nested("attribution", "purpose")),
];

/// `routing_events` — dispatch routing rows and their outcomes.
const ROUTING_EVENTS: &[(&str, Src)] = &[
    ("event", Src::Top("event")),
    ("ts", Src::Top("ts")),
    ("worker_id", Src::Top("worker_id")),
    ("plan_id", Src::Top("plan_id")),
    ("step", Src::Top("step")),
    ("mode", Src::Top("mode")),
    ("label", Src::Top("label")),
    ("tier", Src::Top("tier")),
    ("confidence", Src::Top("confidence")),
    ("cleared", Src::Top("cleared")),
    ("lead_tier", Src::Top("lead_tier")),
    ("ran_tier", Src::Top("ran_tier")),
    ("ran_model", Src::Top("ran_model")),
    ("status", Src::Top("status")),
    ("final_tier", Src::Top("final_tier")),
    ("review_rounds", Src::Top("review_rounds")),
    ("fix_rounds", Src::Top("fix_rounds")),
    ("findings", Src::Top("findings")),
    ("findings_high", Src::Top("findings_high")),
    ("audits", Src::Top("audits")),
    ("cost_micros", Src::Top("cost_micros")),
    ("merge_commit", Src::Top("merge_commit")),
];

/// `findings` — one row per review finding in `.coding/reviews/findings.jsonl`.
const FINDINGS: &[(&str, Src)] = &[
    ("ts", Src::Top("ts")),
    ("worker_id", Src::Top("worker_id")),
    ("plan_id", Src::Top("plan_id")),
    ("step", Src::Top("step")),
    ("finding_id", Src::Top("finding_id")),
    ("severity", Src::Top("severity")),
    ("title", Src::Top("title")),
    ("file", Src::Top("file")),
    ("category", Src::Top("category")),
    ("enforce", Src::Top("enforce")),
    ("model", Src::Top("model")),
    ("tier", Src::Top("tier")),
];

/// `workers` — the live team ledger's worker records.
const WORKERS: &[(&str, Src)] = &[
    ("id", Src::Top("id")),
    ("name", Src::Top("name")),
    ("kind", Src::Top("kind")),
    ("status", Src::Top("status")),
    ("tier", Src::Top("tier")),
    ("model", Src::Top("model")),
    ("plan_id", Src::Top("plan_id")),
    ("plan_step", Src::Top("plan_step")),
    ("review_risk", Src::Top("review_risk")),
    ("created_at_ms", Src::Top("created_at_ms")),
    ("last_activity_ms", Src::Top("last_activity_ms")),
    ("elapsed_ms", Src::Top("elapsed_ms")),
    ("cost_micros", Src::Top("cost_micros")),
    ("agent_cost_micros", Src::Top("agent_cost_micros")),
    ("total_tokens", Src::Top("total_tokens")),
    ("review_rounds", Src::Top("review_rounds")),
    ("fix_rounds", Src::Top("fix_rounds")),
    ("audits", Src::Top("audits")),
    ("audit_target", Src::Top("audit_target")),
    ("audit_tip", Src::Top("audit_tip")),
    ("audit_previous", Src::Top("audit_previous")),
];

/// `checks` — one row per check run of one live worker.
const CHECKS: &[(&str, Src)] = &[
    ("worker_id", Src::Parent("id")),
    ("name", Src::Top("name")),
    ("status", Src::Top("status")),
    ("tip", Src::Top("tip")),
    ("detail", Src::Top("detail")),
];

/// `plans` — the board's plans, titled and kinded from their plan files.
const PLANS: &[(&str, Src)] = &[
    ("id", Src::Top("id")),
    ("status", Src::Top("status")),
    ("created_at_ms", Src::Top("created_at_ms")),
    ("closed_at_ms", Src::Top("closed_at_ms")),
    ("schema", Src::Top("schema")),
    ("title", Src::PlanTitle),
    ("kind", Src::PlanKind),
];

/// `backlog` — one row per backlog item.
const BACKLOG: &[(&str, Src)] = &[
    ("id", Src::Top("id")),
    ("status", Src::Top("status")),
    ("created_at", Src::Top("created_at")),
    ("deferred", Src::Top("deferred")),
    ("plan_id", Src::Top("plan_id")),
    ("title", Src::FirstLine("text")),
    ("text", Src::Top("text")),
];

/// Every table in load and describe order, with the columns it promotes.
const TABLES: &[(&str, &[(&str, Src)])] = &[
    ("llm_requests", LLM_REQUESTS),
    ("routing_events", ROUTING_EVENTS),
    ("findings", FINDINGS),
    ("workers", WORKERS),
    ("checks", CHECKS),
    ("plans", PLANS),
    ("backlog", BACKLOG),
];

/// The line-delimited tables and their files, relative to the project root.
const JSONL_TABLES: &[(&str, &[&str])] = &[
    ("llm_requests", &[".coding", "logs", "trace-index.jsonl"]),
    (
        "routing_events",
        &[".coding", "laya", "dispatch_routing.jsonl"],
    ),
    ("findings", &[".coding", "reviews", "findings.jsonl"]),
];

/// What loading needs besides the connection: where the plan files live.
struct Ctx {
    plans_dir: PathBuf,
}

/// The in-memory history database built from one project's files.
pub struct HistoryDb {
    /// The SQLite connection; a `Mutex` because a progress handler needs
    /// `&mut Connection` while the public API is `&self`.
    conn: Mutex<Connection>,
    /// Malformed source lines (or objects) skipped per table, in table order.
    skipped: Vec<(&'static str, usize)>,
}

impl HistoryDb {
    /// Build the database in memory from the project's history files.
    ///
    /// Every file is optional: a missing one gives an empty table, and a
    /// malformed line is skipped and counted rather than failing the load.
    pub fn load(project_root: &Path) -> Result<HistoryDb, String> {
        let conn = Connection::open_in_memory().map_err(sql_error)?;
        conn.execute_batch("BEGIN").map_err(sql_error)?;
        for &(table, columns) in TABLES {
            create_table(&conn, table, columns)?;
        }
        let ctx = Ctx {
            plans_dir: project_root.join(".coding").join("plans"),
        };
        let mut skipped: Vec<(&'static str, usize)> = Vec::new();
        for &(table, segments) in JSONL_TABLES {
            let path = under(project_root, segments);
            let count = load_jsonl(&conn, table, columns_of(table), &path, &ctx)?;
            skipped.push((table, count));
        }
        let (worker_skips, check_skips) = load_team(&conn, project_root, &ctx)?;
        skipped.push(("workers", worker_skips));
        skipped.push(("checks", check_skips));
        skipped.push(("plans", load_plans(&conn, project_root, &ctx)?));
        let backlog = under(project_root, &[".coding", "backlog.jsonl"]);
        skipped.push((
            "backlog",
            load_jsonl(&conn, "backlog", columns_of("backlog"), &backlog, &ctx)?,
        ));
        conn.execute_batch("COMMIT").map_err(sql_error)?;
        // Read-only from here on: the tables are filled, and no statement may
        // touch the schema or the data even if the statement check missed
        // something.
        conn.execute_batch("PRAGMA query_only = ON")
            .map_err(sql_error)?;
        Ok(HistoryDb {
            conn: Mutex::new(conn),
            skipped,
        })
    }

    /// Describe the database: every table with its columns, row count, two
    /// sample rows, and one example query.
    pub fn describe(&self) -> String {
        let guard = self.lock();
        let mut out = String::new();
        out.push_str(
            "history_query — read-only SQL over this project's own history, rebuilt in memory from its files.\n",
        );
        out.push_str(&format!(
            "One SELECT or WITH statement per call; at most {HISTORY_ROW_CAP} rows, a cell cut to {HISTORY_CELL_CAP} characters, {} s.\n",
            HISTORY_QUERY_TIMEOUT.as_secs()
        ));
        out.push_str("Every table has a raw TEXT column with the source JSON for json_extract.\n");
        for &(table, columns) in TABLES {
            let count = count_rows(&guard, table);
            out.push_str(&format!("\n{table} — {count} rows"));
            if let Some(n) = self.skip_count(table) {
                out.push_str(&format!(" ({n} malformed line(s) skipped)"));
            }
            out.push('\n');
            let mut names: Vec<&str> = columns.iter().map(|(name, _)| *name).collect();
            names.push("raw");
            out.push_str(&format!("  columns: {}\n", names.join(", ")));
            let samples =
                fetch(&guard, &format!("SELECT * FROM {table} LIMIT 2"), 2).unwrap_or_default();
            for row in &samples.1 {
                out.push_str(&format!("  row: {}\n", sample_line(&samples.0, row)));
            }
            if count == 0 {
                out.push_str("  (empty)\n");
            }
        }
        out.push_str(&format!("\nExample: {EXAMPLE_QUERY}\n"));
        out
    }

    /// Run one read-only statement and render its result as a text table.
    pub fn query(&self, sql: &str) -> Result<String, String> {
        self.query_with_timeout(sql, HISTORY_QUERY_TIMEOUT)
    }

    /// [`Self::query`] with an explicit deadline, so a test can prove the
    /// progress handler stops a runaway statement without waiting 5 s.
    fn query_with_timeout(&self, sql: &str, timeout: Duration) -> Result<String, String> {
        let statement = single_statement(sql)?;
        let mut guard = self.lock();
        let conn: &mut Connection = &mut guard;
        let deadline = Instant::now() + timeout;
        conn.progress_handler(1000, Some(move || Instant::now() >= deadline))
            .map_err(sql_error)?;
        let fetched = fetch_capped(conn, &statement, HISTORY_ROW_CAP, timeout);
        let _ = conn.progress_handler(0, None::<fn() -> bool>);
        let (columns, rows, capped) = fetched?;
        let total = if capped {
            count_wrapped(conn, &statement).ok().flatten()
        } else {
            None
        };
        Ok(render_table(
            &columns,
            &rows,
            capped,
            total,
            &self.skip_note(),
        ))
    }

    /// The connection, recovering from a poisoned lock (a panic elsewhere must
    /// not take the read-only view down with it).
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// The skip count of one table, when it is above zero.
    fn skip_count(&self, table: &str) -> Option<usize> {
        self.skipped
            .iter()
            .find(|(name, _)| *name == table)
            .map(|(_, count)| *count)
            .filter(|count| *count > 0)
    }

    /// A one-clause note naming the tables whose malformed lines were skipped.
    fn skip_note(&self) -> String {
        let parts: Vec<String> = self
            .skipped
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(table, count)| format!("{table} {count}"))
            .collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!("; load skipped malformed lines: {}", parts.join(", "))
        }
    }
}

/// The file under `root` named by `segments`.
fn under(root: &Path, segments: &[&str]) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in segments {
        path.push(segment);
    }
    path
}

/// The promoted columns of one table.
fn columns_of(table: &str) -> &'static [(&'static str, Src)] {
    TABLES
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, columns)| *columns)
        .unwrap_or(&[])
}

/// The file's text, or `None` when it is missing or unreadable — an absent
/// history file is an empty table, never an error.
fn read_optional(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// A loader or SQL failure, as the tool surfaces it.
fn sql_error(err: rusqlite::Error) -> String {
    format!("history_query: {err}")
}

/// A failed query, with the deadline reported as such.
fn query_error(err: rusqlite::Error, timeout: Duration) -> String {
    if err.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) {
        format!(
            "the query ran longer than {} and was stopped",
            timeout_label(timeout)
        )
    } else {
        sql_error(err)
    }
}

/// How a deadline reads in a message: `5 s`, or `250 ms` for a test deadline.
fn timeout_label(timeout: Duration) -> String {
    if timeout.subsec_millis() == 0 {
        format!("{} s", timeout.as_secs())
    } else {
        format!("{} ms", timeout.as_millis())
    }
}

/// Create one table: the promoted columns (no declared type, so a JSON value
/// keeps its own type) plus the `raw` JSON column.
fn create_table(conn: &Connection, table: &str, columns: &[(&str, Src)]) -> Result<(), String> {
    let mut defs: Vec<&str> = columns.iter().map(|(name, _)| *name).collect();
    defs.push("raw TEXT");
    conn.execute_batch(&format!("CREATE TABLE {table} ({})", defs.join(", ")))
        .map_err(sql_error)
}

/// A prepared `INSERT` for one table, sized for the promoted columns + `raw`.
fn insert_statement<'a>(
    conn: &'a Connection,
    table: &str,
    width: usize,
) -> Result<rusqlite::Statement<'a>, String> {
    let placeholders = vec!["?"; width].join(", ");
    conn.prepare(&format!("INSERT INTO {table} VALUES ({placeholders})"))
        .map_err(sql_error)
}

/// Convert one JSON value into a SQLite value: null stays null, a boolean
/// becomes 0/1, numbers keep their integer or real form, everything else
/// (including nested objects and arrays) becomes text.
fn json_to_sql(value: Option<&Json>) -> SqlValue {
    match value {
        None | Some(Json::Null) => SqlValue::Null,
        Some(Json::Bool(flag)) => SqlValue::Integer(i64::from(*flag)),
        Some(Json::Number(number)) => {
            if let Some(int) = number.as_i64() {
                SqlValue::Integer(int)
            } else if let Some(float) = number.as_f64() {
                SqlValue::Real(float)
            } else {
                SqlValue::Text(number.to_string())
            }
        }
        Some(Json::String(text)) => SqlValue::Text(text.clone()),
        Some(other) => SqlValue::Text(other.to_string()),
    }
}

/// One row's promoted values, in column order.
fn row_values(
    entry: &Json,
    parent: Option<&Json>,
    columns: &[(&'static str, Src)],
    ctx: &Ctx,
) -> Vec<SqlValue> {
    let plan = if columns
        .iter()
        .any(|(_, src)| matches!(src, Src::PlanTitle | Src::PlanKind))
    {
        let id = entry.get("id").and_then(Json::as_str).unwrap_or_default();
        plan_meta(&ctx.plans_dir, id)
    } else {
        (None, None)
    };
    columns
        .iter()
        .map(|(_, src)| cell_value(entry, parent, *src, &plan))
        .collect()
}

/// One promoted value, resolved through its [`Src`].
fn cell_value(
    entry: &Json,
    parent: Option<&Json>,
    src: Src,
    plan: &(Option<String>, Option<String>),
) -> SqlValue {
    match src {
        Src::Top(key) => json_to_sql(entry.get(key)),
        Src::Nested(outer, inner) => {
            json_to_sql(entry.get(outer).and_then(|nested| nested.get(inner)))
        }
        Src::Parent(key) => parent.map_or(SqlValue::Null, |parent| json_to_sql(parent.get(key))),
        Src::FirstLine(key) => SqlValue::Text(
            entry
                .get(key)
                .and_then(Json::as_str)
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string(),
        ),
        Src::PlanTitle => plan.0.clone().map_or(SqlValue::Null, SqlValue::Text),
        Src::PlanKind => plan.1.clone().map_or(SqlValue::Null, SqlValue::Text),
    }
}

/// A plan file's `# Plan:` title and the line after its `## Kind` heading.
fn plan_meta(plans_dir: &Path, id: &str) -> (Option<String>, Option<String>) {
    if id.is_empty() {
        return (None, None);
    }
    let Some(text) = read_optional(&plans_dir.join(format!("{id}.md"))) else {
        return (None, None);
    };
    let mut title = None;
    let mut kind = None;
    let mut expect_kind = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if title.is_none() {
            if let Some(rest) = trimmed.strip_prefix("# Plan:") {
                let rest = rest.trim();
                if !rest.is_empty() {
                    title = Some(rest.to_string());
                }
            }
        }
        if expect_kind {
            if !trimmed.is_empty() {
                kind = Some(trimmed.to_string());
                expect_kind = false;
            }
        } else if trimmed == "## Kind" {
            expect_kind = true;
        }
    }
    (title, kind)
}

/// Load one line-delimited file into `table`; returns the malformed lines.
fn load_jsonl(
    conn: &Connection,
    table: &str,
    columns: &[(&'static str, Src)],
    path: &Path,
    ctx: &Ctx,
) -> Result<usize, String> {
    let Some(text) = read_optional(path) else {
        return Ok(0);
    };
    let mut statement = insert_statement(conn, table, columns.len() + 1)?;
    let mut skipped = 0usize;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Json>(line) else {
            skipped += 1;
            continue;
        };
        if !entry.is_object() {
            skipped += 1;
            continue;
        }
        let mut values = row_values(&entry, None, columns, ctx);
        values.push(SqlValue::Text(line.to_string()));
        statement
            .execute(params_from_iter(values.iter()))
            .map_err(sql_error)?;
    }
    Ok(skipped)
}

/// Load the live team ledger's workers and their checks.
fn load_team(conn: &Connection, project_root: &Path, ctx: &Ctx) -> Result<(usize, usize), String> {
    let path = under(project_root, &[".coding", "mnemo2", "team.json"]);
    let Some(text) = read_optional(&path) else {
        return Ok((0, 0));
    };
    let Ok(ledger) = serde_json::from_str::<Json>(&text) else {
        return Ok((1, 0));
    };
    let Some(workers) = ledger.get("workers").and_then(Json::as_array) else {
        return Ok((0, 0));
    };
    let worker_columns = columns_of("workers");
    let check_columns = columns_of("checks");
    let mut worker_stmt = insert_statement(conn, "workers", worker_columns.len() + 1)?;
    let mut check_stmt = insert_statement(conn, "checks", check_columns.len() + 1)?;
    let mut skipped_workers = 0usize;
    let mut skipped_checks = 0usize;
    for worker in workers {
        if !worker.is_object() {
            skipped_workers += 1;
            continue;
        }
        let mut values = row_values(worker, None, worker_columns, ctx);
        values.push(SqlValue::Text(worker_raw(worker).to_string()));
        worker_stmt
            .execute(params_from_iter(values.iter()))
            .map_err(sql_error)?;
        for check in worker
            .get("checks")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
        {
            if !check.is_object() {
                skipped_checks += 1;
                continue;
            }
            let mut values = row_values(check, Some(worker), check_columns, ctx);
            values.push(SqlValue::Text(check.to_string()));
            check_stmt
                .execute(params_from_iter(values.iter()))
                .map_err(sql_error)?;
        }
    }
    Ok((skipped_workers, skipped_checks))
}

/// A worker object minus the heavy and private fields, which never reach the
/// `raw` column.
fn worker_raw(worker: &Json) -> Json {
    /// Keys that stay out of `raw` (size and privacy).
    const PRIVATE: [&str; 4] = ["transcript", "brief", "opening_prompt", "inbox"];
    let Some(fields) = worker.as_object() else {
        return Json::Null;
    };
    let mut kept = serde_json::Map::new();
    for (key, value) in fields {
        if PRIVATE.contains(&key.as_str()) {
            continue;
        }
        kept.insert(key.clone(), value.clone());
    }
    Json::Object(kept)
}

/// Load the board's plans; returns the malformed board entries.
fn load_plans(conn: &Connection, project_root: &Path, ctx: &Ctx) -> Result<usize, String> {
    let path = under(project_root, &[".coding", "plans", "board.json"]);
    let Some(text) = read_optional(&path) else {
        return Ok(0);
    };
    let Ok(board) = serde_json::from_str::<Json>(&text) else {
        return Ok(1);
    };
    let Some(plans) = board.get("plans").and_then(Json::as_array) else {
        return Ok(0);
    };
    let columns = columns_of("plans");
    let mut statement = insert_statement(conn, "plans", columns.len() + 1)?;
    let mut skipped = 0usize;
    for plan in plans {
        if !plan.is_object() {
            skipped += 1;
            continue;
        }
        let mut values = row_values(plan, None, columns, ctx);
        values.push(SqlValue::Text(plan.to_string()));
        statement
            .execute(params_from_iter(values.iter()))
            .map_err(sql_error)?;
    }
    Ok(skipped)
}

/// One statement's column names, up to the cap's rows, and whether it was hit.
type Fetched = (Vec<String>, Vec<Vec<SqlValue>>, bool);

/// Fetch at most `cap` rows of `sql`; the flag says whether more exist.
fn fetch_capped(
    conn: &Connection,
    sql: &str,
    cap: usize,
    timeout: Duration,
) -> Result<Fetched, String> {
    let mut statement = conn.prepare(sql).map_err(|err| query_error(err, timeout))?;
    let columns: Vec<String> = statement.column_names().map(str::to_string).collect();
    let mut rows = statement
        .query([])
        .map_err(|err| query_error(err, timeout))?;
    let mut out: Vec<Vec<SqlValue>> = Vec::new();
    let mut capped = false;
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                if out.len() == cap {
                    capped = true;
                    break;
                }
                let mut cells = Vec::with_capacity(columns.len());
                for index in 0..columns.len() {
                    let value = row
                        .get::<_, SqlValue>(index)
                        .map_err(|err| query_error(err, timeout))?;
                    cells.push(value);
                }
                out.push(cells);
            }
            Ok(None) => break,
            Err(err) => return Err(query_error(err, timeout)),
        }
    }
    Ok((columns, out, capped))
}

/// Fetch a few rows without a deadline (used by [`HistoryDb::describe`]).
fn fetch(
    conn: &Connection,
    sql: &str,
    cap: usize,
) -> Result<(Vec<String>, Vec<Vec<SqlValue>>), String> {
    fetch_capped(conn, sql, cap, HISTORY_QUERY_TIMEOUT).map(|(columns, rows, _)| (columns, rows))
}

/// Count the rows a capped query really returns, by wrapping it.
fn count_wrapped(conn: &Connection, sql: &str) -> rusqlite::Result<Option<usize>> {
    let total: i64 = conn.query_row(&format!("SELECT count(*) FROM ({sql})"), [], |row| {
        row.get(0)
    })?;
    Ok(usize::try_from(total).ok())
}

/// Rows in one table.
fn count_rows(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap_or(0)
}

/// One cell as text, with newlines flattened and pipes escaped so the
/// pipe-separated rendering stays parseable.
fn cell_text(value: &SqlValue) -> String {
    let text = match value {
        SqlValue::Null => "NULL".to_string(),
        SqlValue::Integer(int) => int.to_string(),
        SqlValue::Real(float) => float.to_string(),
        SqlValue::Text(text) => text.clone(),
        SqlValue::Blob(bytes) => format!("<{} bytes>", bytes.len()),
    };
    text.replace(['\r', '\n'], " ").replace('|', "\\|")
}

/// Cut `text` to `cap` characters, naming how much was cut.
fn cut(text: &str, cap: usize) -> String {
    let chars = text.chars().count();
    if chars <= cap {
        return text.to_string();
    }
    let head: String = text.chars().take(cap).collect();
    format!("{head}…(+{} chars)", chars - cap)
}

/// One `describe` sample row, as `column=value, column=value, …`.
fn sample_line(columns: &[String], row: &[SqlValue]) -> String {
    let pairs: Vec<String> = columns
        .iter()
        .zip(row)
        .map(|(column, value)| format!("{column}={}", cut(&cell_text(value), SAMPLE_CELL_CHARS)))
        .collect();
    cut(&pairs.join(", "), SAMPLE_LINE_CHARS)
}

/// One query result as a text table: a header row, one line per row, and a
/// footer naming how many rows were shown of how many.
fn render_table(
    columns: &[String],
    rows: &[Vec<SqlValue>],
    capped: bool,
    total: Option<usize>,
    skip_note: &str,
) -> String {
    let mut out = String::new();
    let header: Vec<String> = columns
        .iter()
        .map(|column| cell_text(&SqlValue::Text(column.clone())))
        .collect();
    out.push_str(&header.join(" | "));
    out.push('\n');
    if rows.is_empty() {
        out.push_str("(no rows)\n");
    }
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .map(|value| cut(&cell_text(value), HISTORY_CELL_CAP))
            .collect();
        out.push_str(&cells.join(" | "));
        out.push('\n');
    }
    let mut footer = if capped {
        match total {
            Some(total) => format!("{} of {total} rows shown", rows.len()),
            None => format!("{} rows shown (the query returns more)", rows.len()),
        }
    } else {
        format!("{} rows", rows.len())
    };
    footer.push_str(skip_note);
    out.push_str(&format!("({footer})\n"));
    out
}

/// The refusal every rejected statement gets.
fn refused() -> String {
    ONE_READ_ONLY_STATEMENT.to_string()
}

/// The one statement in `sql`, with its trailing semicolon and comments
/// stripped — or the refusal when it is empty, starts with anything but
/// `SELECT`/`WITH`, or carries a second statement.
fn single_statement(sql: &str) -> Result<String, String> {
    let chars: Vec<char> = sql.chars().collect();
    let start = skip_trivia(&chars, 0);
    if start >= chars.len() {
        return Err(refused());
    }
    let keyword: String = chars[start..]
        .iter()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    let keyword = keyword.to_ascii_uppercase();
    if keyword != "SELECT" && keyword != "WITH" {
        return Err(refused());
    }
    let mut end = chars.len();
    let mut at = start;
    while at < chars.len() {
        match chars[at] {
            ';' => {
                end = at;
                break;
            }
            '\'' | '"' => {
                at = skip_quoted(&chars, at, chars[at]);
                continue;
            }
            '`' => {
                at = skip_quoted(&chars, at, '`');
                continue;
            }
            '[' => {
                at = skip_bracket(&chars, at);
                continue;
            }
            '-' if chars.get(at + 1) == Some(&'-') => {
                at = skip_line_comment(&chars, at);
                continue;
            }
            '/' if chars.get(at + 1) == Some(&'*') => {
                at = skip_block_comment(&chars, at);
                continue;
            }
            _ => at += 1,
        }
    }
    if end < chars.len() && skip_trivia(&chars, end + 1) < chars.len() {
        return Err(refused());
    }
    let statement: String = chars[start..end].iter().collect();
    let statement = statement.trim();
    if statement.is_empty() {
        return Err(refused());
    }
    Ok(statement.to_string())
}

/// Skip whitespace and comments starting at `from`, returning the index of the
/// first character that belongs to a statement.
fn skip_trivia(chars: &[char], from: usize) -> usize {
    let mut at = from;
    loop {
        while at < chars.len() && chars[at].is_whitespace() {
            at += 1;
        }
        if chars.get(at) == Some(&'-') && chars.get(at + 1) == Some(&'-') {
            at = skip_line_comment(chars, at);
            continue;
        }
        if chars.get(at) == Some(&'/') && chars.get(at + 1) == Some(&'*') {
            at = skip_block_comment(chars, at);
            continue;
        }
        return at;
    }
}

/// The index just past a `--` comment.
fn skip_line_comment(chars: &[char], at: usize) -> usize {
    let mut index = at;
    while index < chars.len() && chars[index] != '\n' {
        index += 1;
    }
    index
}

/// The index just past a `/* … */` comment (or the end of the text).
fn skip_block_comment(chars: &[char], at: usize) -> usize {
    let mut index = at + 2;
    while index < chars.len() {
        if chars[index] == '*' && chars.get(index + 1) == Some(&'/') {
            return index + 2;
        }
        index += 1;
    }
    chars.len()
}

/// The index just past a quoted run starting at `at`; a doubled quote is an
/// escaped one, as in SQL.
fn skip_quoted(chars: &[char], at: usize, quote: char) -> usize {
    let mut index = at + 1;
    while index < chars.len() {
        if chars[index] == quote {
            if chars.get(index + 1) == Some(&quote) {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    chars.len()
}

/// The index just past a `[…]` identifier.
fn skip_bracket(chars: &[char], at: usize) -> usize {
    let mut index = at + 1;
    while index < chars.len() {
        if chars[index] == ']' {
            return index + 1;
        }
        index += 1;
    }
    chars.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Write `text` to `root`/`segments`, creating the folders.
    fn write(root: &Path, segments: &[&str], text: &str) -> PathBuf {
        let path = under(root, segments);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, text).unwrap();
        path
    }

    /// A project holding a small version of every history file.
    fn fixture() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[".coding", "logs", "trace-index.jsonl"],
            concat!(
                r#"{"id":1,"ts_ms":1796076353163,"model":"deepseek-v4.1-flash","provider":"Ollama","http_status":200,"usage":{"prompt":18571,"completion":118,"reasoning":0,"cached":18048},"finish_reason":"tool_calls","is_complete":true,"ttft_ms":610,"generation_ms":313,"server_ms":470,"connect_ms":610,"stall_ms":0,"backoff_ms":null,"error":null,"cancelled":false,"run_id":"r1796061981066-3200-1","attribution":{"actor_kind":"worker","agent_name":"mutGuard01","worker_id":"mutGuard01","plan_id":"a4cdac51","plan_step":1,"turn_id":"1796076353070-3","purpose":"turn"}}"#,
                "\n",
                // An old line: no usage, no attribution.
                r#"{"id":2,"ts_ms":1796076354101,"model":"glm-5.3","provider":"Adsk","http_status":200,"finish_reason":"stop","is_complete":true,"cancelled":true}"#,
                "\n",
            ),
        );
        write(
            root,
            &[".coding", "laya", "dispatch_routing.jsonl"],
            concat!(
                r#"{"event":"route","ts":1793791563174,"worker_id":"agentTestWait178","plan_id":"a4837353","step":1,"mode":"shadow","label":"routine","tier":"average","confidence":0.4866,"probabilities":{"hard":0.4232,"routine":0.4866,"trivial":0.0902},"threshold":0.525,"cleared":false,"lead_tier":"simple","ran_tier":"simple","ran_model":"Ollama Cloud/deepseek-v4.1-flash:1017"}"#,
                "\n",
                r#"{"event":"outcome","ts":1793792238857,"worker_id":"agentTestWait178","plan_id":"a4837353","step":1,"status":"merged","final_tier":"simple","review_rounds":1,"fix_rounds":0,"findings":0,"findings_high":0,"audits":0,"cost_micros":108512,"merge_commit":"abc1234"}"#,
                "\n",
            ),
        );
        write(
            root,
            &[".coding", "reviews", "findings.jsonl"],
            concat!(
                r#"{"ts":1795023630218,"worker_id":"editStats1","plan_id":"f89fd63d","step":4,"finding_id":"f-3739d38b","severity":"low","title":"A finding","file":"src-tauri/src/x.rs","category":"incomplete-classification","enforce":"test","model":"deepseek-flash","tier":"medium"}"#,
                "\n",
            ),
        );
        write(
            root,
            &[".coding", "mnemo2", "team.json"],
            r#"{"workers":[{"id":"keepMe0001","name":"keepMe0001","kind":"implementation","status":"done","tier":"routine","model":"deepseek-v4.1-flash","plan_id":"aaaa0001","plan_step":1,"review_risk":"standard","created_at_ms":1795000000000,"last_activity_ms":1795000060000,"elapsed_ms":60000,"cost_micros":1000,"agent_cost_micros":500,"total_tokens":900,"review_rounds":1,"fix_rounds":0,"audits":0,"transcript":[{"role":"system","content":"secret"}],"brief":"secret brief","opening_prompt":"secret prompt","inbox":["queued"],"checks":[{"name":"cargo test","status":"passed","detail":"exit code 0","tip":"abc1234"},{"name":"cargo clippy","status":"failed","detail":"loose ends","tip":"abc1234"}]}]}"#,
        );
        write(
            root,
            &[".coding", "plans", "board.json"],
            r#"{"plans":[{"id":"aaaa0001","status":"open","created_at_ms":1793315412638,"closed_at_ms":null,"schema":"spec-driven@1"}]}"#,
        );
        write(
            root,
            &[".coding", "plans", "aaaa0001.md"],
            "# Plan: Wire the history view\n\n## Goal\nG.\n\n## Kind\nimplementation\n\n## Steps\n- [ ] 1. one\n",
        );
        write(
            root,
            &[".coding", "backlog.jsonl"],
            concat!(
                r#"{"id":"bounce01","text":"Fix the thing\n\nMore detail here.","status":"pending","created_at":1788994915,"deferred":false,"plan_id":null}"#,
                "\n",
            ),
        );
        dir
    }

    /// Rows in one table.
    fn row_count(db: &HistoryDb, table: &str) -> i64 {
        let conn = db.lock();
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    #[test]
    fn history_db_loads_every_table() {
        let dir = fixture();
        let db = HistoryDb::load(dir.path()).unwrap();
        assert_eq!(row_count(&db, "llm_requests"), 2);
        assert_eq!(row_count(&db, "routing_events"), 2);
        assert_eq!(row_count(&db, "findings"), 1);
        assert_eq!(row_count(&db, "workers"), 1);
        assert_eq!(row_count(&db, "checks"), 2);
        assert_eq!(row_count(&db, "plans"), 1);
        assert_eq!(row_count(&db, "backlog"), 1);

        let calls = db
            .query("SELECT model, prompt_tokens, cached_tokens FROM llm_requests WHERE id = 1")
            .unwrap();
        assert!(
            calls.contains("deepseek-v4.1-flash | 18571 | 18048"),
            "{calls}"
        );
        // An old line without usage or attribution keeps NULLs.
        let old = db
            .query("SELECT prompt_tokens, plan_id FROM llm_requests WHERE id = 2")
            .unwrap();
        assert!(old.contains("NULL | NULL"), "{old}");
        let outcome = db
            .query("SELECT status, final_tier, review_rounds, merge_commit FROM routing_events WHERE event = 'outcome'")
            .unwrap();
        assert!(
            outcome.contains("merged | simple | 1 | abc1234"),
            "{outcome}"
        );
        // The raw column reaches every field.
        let turn = db
            .query(
                "SELECT json_extract(raw, '$.attribution.turn_id') FROM llm_requests WHERE id = 1",
            )
            .unwrap();
        assert!(turn.contains("1796076353070-3"), "{turn}");
        let probability = db
            .query("SELECT json_extract(raw, '$.probabilities.hard') FROM routing_events WHERE event = 'route'")
            .unwrap();
        assert!(probability.contains("0.4232"), "{probability}");
        // A plan joins its file's title and kind; a backlog row's title is the
        // first line of its text.
        let plans = db.query("SELECT title, kind FROM plans").unwrap();
        assert!(
            plans.contains("Wire the history view | implementation"),
            "{plans}"
        );
        let backlog = db.query("SELECT title, status FROM backlog").unwrap();
        assert!(backlog.contains("Fix the thing | pending"), "{backlog}");
        // A check row carries its worker's id.
        let checks = db
            .query("SELECT worker_id, name, status FROM checks ORDER BY name")
            .unwrap();
        assert!(
            checks.contains("keepMe0001 | cargo clippy | failed"),
            "{checks}"
        );
        assert!(
            checks.contains("keepMe0001 | cargo test | passed"),
            "{checks}"
        );
    }

    #[test]
    fn history_db_refuses_writes_and_second_statements() {
        let dir = fixture();
        let findings = under(dir.path(), &[".coding", "reviews", "findings.jsonl"]);
        let before = std::fs::read_to_string(&findings).unwrap();
        let db = HistoryDb::load(dir.path()).unwrap();
        for sql in [
            "INSERT INTO findings (title) VALUES ('x')",
            "DELETE FROM findings",
            "UPDATE findings SET title = 'x'",
            "DROP TABLE findings",
            "PRAGMA query_only = OFF",
            "ATTACH DATABASE 'other.db' AS other",
            "SELECT 1; DELETE FROM findings",
            "SELECT 1; SELECT 2",
            "",
            "   -- only a comment",
        ] {
            let refused = db.query(sql).expect_err(sql);
            assert_eq!(refused, ONE_READ_ONLY_STATEMENT, "{sql}");
        }
        assert_eq!(std::fs::read_to_string(&findings).unwrap(), before);
        // A leading comment and a trailing semicolon are still one statement.
        let commented = db
            .query("-- a comment\nSELECT finding_id FROM findings;")
            .unwrap();
        assert!(commented.contains("f-3739d38b"), "{commented}");
        let cte = db
            .query("/* block */ WITH one AS (SELECT 1 AS n) SELECT n FROM one")
            .unwrap();
        assert!(cte.contains("1"), "{cte}");
        let quoted = db.query("SELECT 'a;b' AS text").unwrap();
        assert!(quoted.contains("a;b"), "{quoted}");
    }

    #[test]
    fn history_db_caps_rows_and_cells() {
        let dir = tempfile::tempdir().unwrap();
        let long_title = "x".repeat(1000);
        let mut lines = String::new();
        for index in 0..300 {
            lines.push_str(&format!(
                "{{\"finding_id\":\"f-{index}\",\"title\":\"{long_title}\"}}\n"
            ));
        }
        write(
            dir.path(),
            &[".coding", "reviews", "findings.jsonl"],
            &lines,
        );
        let db = HistoryDb::load(dir.path()).unwrap();
        let capped = db.query("SELECT finding_id FROM findings").unwrap();
        assert!(capped.contains("(200 of 300 rows shown)"), "{capped}");
        // header + 200 rows + footer
        assert_eq!(capped.lines().count(), 202);
        let cell = db.query("SELECT title FROM findings LIMIT 1").unwrap();
        let line = cell.lines().nth(1).unwrap();
        assert!(line.contains("(+700 chars)"), "{cell}");
        assert!(line.chars().count() < HISTORY_CELL_CAP + 30, "{cell}");
    }

    #[test]
    fn history_db_skips_malformed_lines() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            &[".coding", "reviews", "findings.jsonl"],
            "{\"finding_id\":\"f-1\",\"title\":\"ok\"}\n{not json}\n\n",
        );
        let db = HistoryDb::load(dir.path()).unwrap();
        assert_eq!(row_count(&db, "findings"), 1);
        let described = db.describe();
        assert!(
            described.contains("findings — 1 rows (1 malformed line(s) skipped)"),
            "{described}"
        );
        let answer = db.query("SELECT finding_id FROM findings").unwrap();
        assert!(
            answer.contains("load skipped malformed lines: findings 1"),
            "{answer}"
        );
    }

    #[test]
    fn history_db_strips_worker_transcripts() {
        let dir = fixture();
        let db = HistoryDb::load(dir.path()).unwrap();
        let raw = db
            .query(
                "SELECT json_extract(raw, '$.transcript'), json_extract(raw, '$.brief'), \
                 json_extract(raw, '$.opening_prompt'), json_extract(raw, '$.inbox'), \
                 json_extract(raw, '$.name') FROM workers",
            )
            .unwrap();
        assert!(
            raw.contains("NULL | NULL | NULL | NULL | keepMe0001"),
            "{raw}"
        );
        // Everything else stays in raw.
        let tier = db
            .query("SELECT json_extract(raw, '$.tier'), tier FROM workers")
            .unwrap();
        assert!(tier.contains("routine | routine"), "{tier}");
    }

    #[test]
    fn history_db_missing_files_give_empty_tables() {
        let dir = tempfile::tempdir().unwrap();
        let db = HistoryDb::load(dir.path()).unwrap();
        let described = db.describe();
        for table in [
            "llm_requests",
            "routing_events",
            "findings",
            "workers",
            "checks",
            "plans",
            "backlog",
        ] {
            assert!(
                described.contains(&format!("\n{table} — 0 rows")),
                "{table} is not described: {described}"
            );
        }
        let answer = db.query("SELECT * FROM llm_requests").unwrap();
        assert!(answer.contains("(no rows)"), "{answer}");
        assert!(answer.contains("(0 rows)"), "{answer}");
    }

    #[test]
    fn history_db_stops_a_runaway_query() {
        assert_eq!(timeout_label(HISTORY_QUERY_TIMEOUT), "5 s");
        let dir = tempfile::tempdir().unwrap();
        let db = HistoryDb::load(dir.path()).unwrap();
        let started = Instant::now();
        let err = db
            .query_with_timeout(
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000000) \
                 SELECT count(*) FROM c",
                Duration::from_millis(100),
            )
            .expect_err("the runaway query must be stopped");
        assert!(
            err.contains("ran longer than 100 ms and was stopped"),
            "{err}"
        );
        assert!(
            started.elapsed() < HISTORY_QUERY_TIMEOUT,
            "the query was stopped early: {:?}",
            started.elapsed()
        );
    }
}
