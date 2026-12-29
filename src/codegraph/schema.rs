// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! SQLite schema for the CodeGraph store.
//!
//! Tables:
//! - `cg_files` — one row per indexed source file (path, content hash, mtime,
//!   plus `indexed_at_ms`: the millis clock of the pass that recorded the
//!   row — the racy-mtime guard, see [`apply_schema`])
//! - `cg_symbols` — one row per defined symbol (functions, structs, …)
//! - `cg_symbol_text` — one row per real symbol: its signature + doc
//!   comment and the hash of the embedding chunk built from them (plan
//!   d3336a8a step 9; the synthetic module rows carry none)
//! - `cg_symbol_vec` — one row per embedded symbol: the vector, the
//!   embedding model that produced it, and the text hash it was built
//!   from — a model or text change re-embeds lazily
//! - `cg_edges` — resolved relationships between symbols (calls / imports /
//!   contains), indexed in both directions for neighborhood queries
//! - `cg_refs` — unresolved per-file references. Persisting these lets
//!   `Store::rebuild_edges` re-resolve every cross-file edge after any file
//!   changes, without re-parsing the unchanged files. The `kind` column is
//!   the persisted form of `RefKind`: `"call"`, `"method_call"` (receiver
//!   syntax, plan 0d53d659), `"import"`.
//! - `cg_content` — FTS5 full-text index of every source line, the
//!   index-backed path for the `search` tool's literal queries.
//! - `cg_content_meta` — one row per file (path → content hash). It doubles
//!   as the backfill detector: indexed files without a meta row predate the
//!   content index and need a rebuild.
//! - `cg_extract_meta` — one row per file (path → [`EXTRACTOR_VERSION`]),
//!   the extractor-semantics backfill detector: files stamped with an
//!   older (or missing) version predate a change in what the extractor
//!   persists (v1: refs carry the method-call shape, plan 0d53d659;
//!   v2: each symbol persists its signature + doc comment for semantic
//!   code search, plan d3336a8a step 9; v3: the embedding chunk carries
//!   the name's split words, the enclosing type and the body excerpt,
//!   plan d3336a8a step 15) and need one re-parse — their
//!   rows cannot be re-derived in place.
//! - `cg_oversize` — one row per source file over the index size cap
//!   ([`crate::tool::agent::search::SEARCH_MAX_FILE_BYTES`], plan
//!   f62b8b5b): the index pass's size partition records the oversize
//!   paths its 1 MB guard skips, so the search tools' index-served
//!   queries can scan exactly those files — no silent miss, no per-query
//!   tree walk. Rewritten whole by each index pass when the set changed.
//!
//! The DB is a derivable cache (gitignored, rebuilt from source on startup),
//! so the schema is applied idempotently with `CREATE TABLE IF NOT EXISTS`
//! and carries almost no migration machinery: a breaking schema change ships
//! by deleting the file and letting the next index run rebuild it. The one
//! exception is an additive column the indexer can backfill by re-reading
//! files (today: `cg_files.indexed_at_ms`), which is added in place so an
//! existing DB does not lose its incremental state over one cheap hash pass.

use rusqlite::Connection;

use crate::error::Result;

/// The version of the extractor's persisted output semantics, stamped per
/// file in `cg_extract_meta` on every upsert. Bump it whenever a change
/// alters what `extract_file` persists (v1: `RefKind::MethodCall` — refs
/// record receiver syntax so the resolver can refuse cross-language and
/// method-call-to-free-fn targets, plan 0d53d659; v2: every real symbol
/// persists its signature + doc comment for the semantic code search's
/// embedding chunk, plan d3336a8a step 9; v3: the chunk text gains the
/// name's split words, the enclosing type and the body excerpt, so every
/// text hash changes and every symbol re-embeds lazily, plan d3336a8a
/// step 15; v4: C# symbols from every conditional branch, C# unions, and
/// `a?.B()` as a method call, plan cb0e3c7a). A plain index pass re-parses
/// stamped-older files exactly once — same backfill shape as
/// `cg_content_meta`, never perpetual.
pub const EXTRACTOR_VERSION: i64 = 4;

/// Enable the same pragmas the memory store relies on: WAL (concurrent readers
/// never block the background index writer), a busy timeout so a reader waits
/// out a momentary commit instead of erroring, and `synchronous=NORMAL` (safe
/// under WAL, skips one fsync per commit).
pub fn apply_pragmas(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA busy_timeout=5000;
         PRAGMA synchronous=NORMAL;",
    )?;
    Ok(())
}

/// Apply the schema to a fresh (or existing) connection. Idempotent.
pub fn apply_schema(conn: &Connection) -> Result<()> {
    apply_pragmas(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS cg_files (
            path          TEXT PRIMARY KEY,
            content_hash  TEXT NOT NULL,
            mtime         INTEGER NOT NULL,
            indexed_at    INTEGER NOT NULL,
            -- The millis clock of the index pass that recorded `mtime` —
            -- the racy-mtime guard (plan f56d7f6a). A row may take the
            -- mtime fast path only when its mtime is safely older than
            -- this clock; NULL (rows from before the column existed) is
            -- treated as racy, so the file is hashed once and the clock
            -- is recorded by that pass.
            indexed_at_ms INTEGER
        );

        CREATE TABLE IF NOT EXISTS cg_symbols (
            id         TEXT PRIMARY KEY,
            name       TEXT NOT NULL,
            kind       TEXT NOT NULL,
            file       TEXT NOT NULL,
            start_line INTEGER NOT NULL,
            end_line   INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_cg_symbols_name ON cg_symbols(name);
        CREATE INDEX IF NOT EXISTS idx_cg_symbols_file ON cg_symbols(file);

        -- Symbol text (plan d3336a8a step 9): one row per REAL symbol —
        -- the signature + doc comment the semantic code search embeds,
        -- with the embedding chunk's text hash keying incremental
        -- embedding (the synthetic module rows carry none: no source
        -- anchor). Keyed by symbol id; written on every upsert, pruned
        -- when the symbol vanishes.
        CREATE TABLE IF NOT EXISTS cg_symbol_text (
            symbol_id TEXT PRIMARY KEY,
            signature TEXT NOT NULL,
            doc       TEXT NOT NULL,
            text_hash TEXT NOT NULL
        );

        -- Symbol vectors (plan d3336a8a step 9): one row per embedded
        -- symbol, `model` recording which embedding model produced the
        -- vector (a model change re-embeds lazily: the pass re-embeds
        -- rows whose model differs or whose text hash drifted). `vec` is
        -- raw little-endian f32 bytes, `dim` the model's dimension.
        CREATE TABLE IF NOT EXISTS cg_symbol_vec (
            symbol_id TEXT PRIMARY KEY,
            model     TEXT NOT NULL,
            dim       INTEGER NOT NULL,
            vec       BLOB NOT NULL,
            text_hash TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS cg_edges (
            from_id TEXT NOT NULL,
            to_id   TEXT NOT NULL,
            kind    TEXT NOT NULL,
            UNIQUE(from_id, to_id, kind)
        );
        CREATE INDEX IF NOT EXISTS idx_cg_edges_from ON cg_edges(from_id);
        CREATE INDEX IF NOT EXISTS idx_cg_edges_to ON cg_edges(to_id);

        CREATE TABLE IF NOT EXISTS cg_refs (
            file    TEXT NOT NULL,
            from_id TEXT NOT NULL,
            name    TEXT NOT NULL,
            kind    TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_cg_refs_file ON cg_refs(file);

        -- Full-text content index: one row per source line. `path`/`line`
        -- are stored but not tokenized (UNINDEXED); `text` is tokenized by
        -- the default unicode61 tokenizer (underscore is a separator, so
        -- snake_case identifiers index as adjacent tokens — phrase queries
        -- still find them).
        CREATE VIRTUAL TABLE IF NOT EXISTS cg_content USING fts5(
            path UNINDEXED,
            line UNINDEXED,
            text
        );
        CREATE TABLE IF NOT EXISTS cg_content_meta (
            path         TEXT PRIMARY KEY,
            content_hash TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS cg_extract_meta (
            path    TEXT PRIMARY KEY,
            version INTEGER NOT NULL
        );

        -- Files over the index size cap (plan f62b8b5b): the index
        -- pass's size partition records every source file its 1 MB
        -- guard skips, so the search tools' index-served queries can
        -- scan exactly those files instead of missing them — never a
        -- per-query tree walk. Rewritten whole when the set changed.
        CREATE TABLE IF NOT EXISTS cg_oversize (
            path TEXT PRIMARY KEY
        );
        "#,
    )?;
    // Existing DBs predate `cg_files.indexed_at_ms` and CREATE TABLE IF NOT
    // EXISTS never adds a column — add it in place (idempotent). Old rows
    // get NULL, which the indexer treats as racy: it hashes the file once
    // (no re-parse) and records the clock, so incremental state survives
    // and EXTRACTOR_VERSION stays untouched (a bump would force a full
    // re-extraction, which this column never needs).
    migrate_add_column_if_missing(conn, "cg_files", "indexed_at_ms", "INTEGER")?;
    Ok(())
}

/// Add `column` to `table` when it is missing (no-op on fresh DBs). `decl` is
/// the SQLite column declaration for `ALTER TABLE … ADD COLUMN`; an existing
/// DB's rows get the declaration's default (NULL when none is given).
fn migrate_add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    decl: &str,
) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(());
        }
    }
    conn.execute_batch(&format!(
        "ALTER TABLE {table} ADD COLUMN {column} {decl};"
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_applies_and_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        apply_schema(&conn).unwrap();
        apply_schema(&conn).unwrap(); // second application must not error
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM cg_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        // The FTS5 content table exists and answers a phrase query (bundled
        // SQLite carries FTS5 — the memory store's fts5 test proves it too).
        conn.execute(
            "INSERT INTO cg_content (path, line, text) VALUES ('a.rs', 1, 'fn helper() {}')",
            [],
        )
        .unwrap();
        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cg_content WHERE cg_content MATCH '\"helper\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
        // The step-9 tables exist and round-trip (schema.rs, plan
        // d3336a8a): one text row + one vector row keyed by symbol id.
        conn.execute(
            "INSERT INTO cg_symbol_text (symbol_id, signature, doc, text_hash)
             VALUES ('a.rs::helper::1', 'fn helper()', 'Docs it.', 'h1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cg_symbol_vec (symbol_id, model, dim, vec, text_hash)
             VALUES ('a.rs::helper::1', 'jina-embeddings-v2-base-code', 2, X'0000803F00000040', 'h1')",
            [],
        )
        .unwrap();
        let stored: (String, i64, Vec<u8>, String) = conn
            .query_row(
                "SELECT model, dim, vec, text_hash FROM cg_symbol_vec WHERE symbol_id = 'a.rs::helper::1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(stored.0, "jina-embeddings-v2-base-code");
        assert_eq!(stored.1, 2);
        assert_eq!(stored.2, vec![0x0, 0x0, 0x80, 0x3f, 0x0, 0x0, 0x0, 0x40]);
        assert_eq!(stored.3, "h1");
    }

    #[test]
    fn an_old_db_gains_the_index_clock_column() {
        // Plan f56d7f6a: a DB created before `indexed_at_ms` existed must
        // not lose its incremental state or force a re-extraction — the
        // column is added in place, its old rows read as NULL (the indexer
        // treats that as racy: one hash pass, then the clock is recorded).
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE cg_files (
                 path         TEXT PRIMARY KEY,
                 content_hash TEXT NOT NULL,
                 mtime        INTEGER NOT NULL,
                 indexed_at   INTEGER NOT NULL
             );
             INSERT INTO cg_files VALUES ('a.rs', 'h1', 100, 5);",
        )
        .unwrap();
        apply_schema(&conn).unwrap();
        apply_schema(&conn).unwrap(); // idempotent: the ALTER runs once
        let clock: Option<i64> = conn
            .query_row(
                "SELECT indexed_at_ms FROM cg_files WHERE path = 'a.rs'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(clock, None, "a pre-column row reads as racy (no clock)");
        // The column is really there: a value round-trips.
        conn.execute(
            "UPDATE cg_files SET indexed_at_ms = 123 WHERE path = 'a.rs'",
            [],
        )
        .unwrap();
        let clock: Option<i64> = conn
            .query_row(
                "SELECT indexed_at_ms FROM cg_files WHERE path = 'a.rs'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(clock, Some(123));
    }
}
