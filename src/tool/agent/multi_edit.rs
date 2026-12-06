// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `multi_edit` — atomic multi-file edits with ONE combined diff preview.
//!
//! `files: [{path, ops}]` — every file's ops are applied IN MEMORY, in order,
//! and only after ALL files prepare successfully is anything written: a
//! failing op aborts the whole call with NO write anywhere (every file stays
//! byte-identical). `ops` is the same polymorphic array `file_edit` carries —
//! compact line ops (`i`/`b`/`d`/`r` verbs, ranges, payloads) and anchor
//! objects (plan 2e27f896, engine in [`crate::tool::agent::edit_ops`]) — and
//! the approval prompt renders ONE combined diff covering every changed file
//! ([`ApprovalPreview::MultiDiff`]). The emission-artifact guard is the same
//! one `file_edit` runs (so the verdict for a given op is identical), and
//! `artifact_check: false` skips it for the whole call (backlog 08d2125d).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::error::Result;
use crate::provider::{ApprovalPreview, ToolSchema};
use crate::tool::agent::edit_ops::{apply_ops, compute_diff, parse_ops, validate_op_items};
use crate::tool::agent::sandbox::Sandbox;
use crate::tool::agent::tool_contract;
use crate::tool::{SafetyLevel, Tool, ToolCategory, ToolResult};

/// Soft cap on the combined approval-preview diff size (chars). Mirrors
/// file_edit / file_write (M3).
const PREVIEW_DIFF_CHAR_BUDGET: usize = 120_000;

/// Arguments for `multi_edit`.
#[derive(Debug, Clone, Deserialize)]
pub struct MultiEditArgs {
    /// The files to edit, each with its own ops array.
    #[serde(default)]
    pub files: Option<Vec<MultiEditFile>>,
    /// Escape hatch (backlog 08d2125d): when explicitly `false`, skip the
    /// emission-artifact validation for EVERY file in the call — the last
    /// resort for a legitimate edit the guard false-tripped. Verify the
    /// result yourself first (`cargo check`, `rustfmt --check <file>`); the
    /// call stays approval-gated as usual. Default: validate.
    #[serde(default)]
    pub artifact_check: Option<bool>,
}

/// One file entry in a `multi_edit` call.
#[derive(Debug, Clone, Deserialize)]
pub struct MultiEditFile {
    /// Path to the file, relative to the project root.
    pub path: String,
    /// The ops array — the same forms as `file_edit`'s `ops` (compact line-op
    /// strings and anchor objects). The legacy `edits` key is accepted too.
    #[serde(default, alias = "edits")]
    pub ops: Option<Vec<serde_json::Value>>,
}

/// One file's fully prepared edit — still in memory; nothing is written until
/// every entry in the call has prepared successfully (the atomicity seam).
struct PreparedFile {
    /// The path as the caller named it (messages + success output).
    path: String,
    /// The sandbox-validated target (what the write phase writes).
    validated: PathBuf,
    /// This file's own unified diff (concatenated into the combined one).
    diff: String,
    /// The bytes as they were before this call's ops — the pre-write
    /// content `note_write` needs once the file is on disk (plan f89fd63d
    /// step 2).
    original_content: String,
    new_content: String,
    notes: Vec<String>,
}

/// The `multi_edit` tool.
pub struct MultiEditTool {
    sandbox: Sandbox,
}

impl MultiEditTool {
    /// Create the tool bound to `sandbox` (every path check routes through it).
    pub fn new(sandbox: Sandbox) -> Self {
        Self { sandbox }
    }
}

/// Prefix a file entry's error with the tool name, the entry index, and the
/// path — the engine's own messages name the op index inside it, so every
/// rejection is traceable to one entry and one op. `NotFound` (the drift
/// class) is preserved so the stale-read steering gate still arms.
fn file_error(idx: usize, path: &str, source: crate::error::Error) -> crate::error::Error {
    match source {
        crate::error::Error::NotFound(msg) => {
            crate::error::Error::NotFound(format!("multi_edit: files[{idx}] '{path}': {msg}"))
        }
        other => crate::error::Error::InvalidInput(format!(
            "multi_edit: files[{idx}] '{path}': {other}"
        )),
    }
}

/// Validate the call's shape and parse every entry's ops: `files` non-empty,
/// every path non-empty, every `ops` non-empty and parseable with its anchor
/// items validated by the shared engine. Returns the parsed ops per entry.
/// Path uniqueness is NOT checked here — raw spellings are not the identity
/// (`a.txt` and `./a.txt` are one file), so the duplicate guard runs on the
/// sandbox-validated targets in `prepare_files`.
fn validate_files(
    args: &MultiEditArgs,
    received_note: &str,
) -> Result<Vec<(String, Vec<crate::tool::agent::edit_ops::EditOp>)>> {
    let files = args.files.as_deref().ok_or_else(|| {
        // Backlog 05a0905f: the received-note makes the bare text
        // self-diagnosing — a truncated call shows its own byte count,
        // keys and tail instead of inviting an identical retry.
        crate::error::Error::InvalidInput(format!(
            "files is required — provide at least one {{path, ops}} entry{received_note}"
        ))
    })?;
    if files.is_empty() {
        return Err(crate::error::Error::InvalidInput(
            "files is empty — provide at least one {path, ops} entry".into(),
        ));
    }
    let mut out = Vec::with_capacity(files.len());
    for (idx, file) in files.iter().enumerate() {
        if file.path.trim().is_empty() {
            return Err(crate::error::Error::InvalidInput(format!(
                "files[{idx}].path is empty — every entry needs a file path"
            )));
        }
        let values = file.ops.as_deref().ok_or_else(|| {
            crate::error::Error::InvalidInput(format!(
                "files[{idx}] '{}': ops is required — provide at least one op{received_note}",
                file.path
            ))
        })?;
        if values.is_empty() {
            return Err(crate::error::Error::InvalidInput(format!(
                "files[{idx}] '{}': ops is empty — provide at least one op",
                file.path
            )));
        }
        let ops = parse_ops(values).map_err(|e| file_error(idx, &file.path, e))?;
        validate_op_items(&ops).map_err(|e| file_error(idx, &file.path, e))?;
        out.push((file.path.clone(), ops));
    }
    Ok(out)
}

/// Prepare every file's edit IN MEMORY: validate the path through the
/// sandbox, refuse duplicate/directory/protected targets, read the file,
/// apply its ops, and diff. NO WRITE happens here — any error aborts the
/// whole call before a single byte reaches disk (the atomicity contract).
///
/// The duplicate guard keys on the sandbox-VALIDATED target, not the raw
/// spelling: `a.txt` and `./a.txt` are the same file, and two entries for one
/// file prepare against the same original, then write in order with the LAST
/// entry winning — silently dropping the first entry's edit while the
/// combined preview claimed both applied (review L2).
fn prepare_files(
    sandbox: &Sandbox,
    args: &MultiEditArgs,
    received_note: &str,
) -> Result<Vec<PreparedFile>> {
    let entries = validate_files(args, received_note)?;
    let mut prepared = Vec::with_capacity(entries.len());
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(entries.len());
    for (idx, (path, ops)) in entries.into_iter().enumerate() {
        let validated = sandbox
            .validate(Path::new(&path))
            .map_err(|e| file_error(idx, &path, e))?;
        if !seen.insert(validated.clone()) {
            return Err(crate::error::Error::InvalidInput(format!(
                "files[{idx}] '{path}' appears twice — merge its ops into one entry"
            )));
        }
        if validated.is_dir() {
            return Err(crate::error::Error::InvalidInput(format!(
                "multi_edit: files[{idx}] '{path}' is a directory, not a file — \
                 read_files on it returns its listing"
            )));
        }
        sandbox
            .refuse_if_protected(&validated)
            .map_err(|e| file_error(idx, &path, e))?;
        let content = match std::fs::read_to_string(&validated) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(crate::error::Error::NotFound(format!(
                    "multi_edit: files[{idx}] '{path}' does not exist — multi_edit edits \
                     existing files; use file_write to create it first"
                )))
            }
            Err(e) => return Err(file_error(idx, &path, crate::error::Error::Io(e))),
        };
        // The read-receipt cites resolve against the CURRENT bytes BEFORE
        // any op applies (backlog 3fdc605f): drift hard-fails with the
        // fresh-read steering and nothing is written.
        let ops = crate::tool::agent::edit_ops::resolve_read_anchors(&validated, &content, ops)
            .map_err(|e| file_error(idx, &path, e))?;
        let (new_content, notes) = apply_ops(
            &path,
            &content,
            &ops,
            false,
            args.artifact_check != Some(false),
            &validated,
        )
        .map_err(|e| file_error(idx, &path, e))?;
        let diff = compute_diff(&path, &content, &new_content);
        prepared.push(PreparedFile {
            path,
            validated,
            diff,
            original_content: content,
            new_content,
            notes,
        });
    }
    Ok(prepared)
}

/// The combined diff: each file's own unified diff concatenated (every one
/// carries its own `--- path` / `+++ path` header, so the result renders as
/// one multi-file diff).
fn combined_diff(prepared: &[PreparedFile]) -> String {
    let mut out = String::new();
    for file in prepared {
        out.push_str(&file.diff);
    }
    out
}

/// Truncate a preview diff to the soft cap (the shared file_edit/file_write
/// shape — a preview is advisory, the write carries the full change).
fn truncate_preview(diff: String) -> String {
    if diff.chars().count() > PREVIEW_DIFF_CHAR_BUDGET {
        let mut d: String = diff.chars().take(PREVIEW_DIFF_CHAR_BUDGET).collect();
        d.push_str("\n… [preview truncated for size] …\n");
        d
    } else {
        diff
    }
}

/// The write-phase failure report: which files fully landed, the FAILED file
/// called out in its own clause (a `std::fs::write` truncates its target
/// before writing, so that file may be truncated or partial — it is never
/// "byte-identical"), and only the tail AFTER it claimed untouched. Slicing
/// the untouched suffix at the failed index instead would list the failed
/// file under "not written" (review L3).
fn write_failure_message(
    prepared: &[PreparedFile],
    failed_idx: usize,
    written: &[String],
    err: &std::io::Error,
) -> String {
    let failed = prepared[failed_idx].path.as_str();
    let not_written: Vec<&str> = prepared[failed_idx + 1..]
        .iter()
        .map(|f| f.path.as_str())
        .collect();
    format!(
        "multi_edit: failed to write '{failed}': {err} — written: {written:?}; \
         '{failed}' may be truncated/partial; not written (byte-identical): \
         {not_written:?}"
    )
}

/// Plan f89fd63d step 4 (c): the one-line note a flattened call's success
/// output ends with, naming the declared shape. Shared with the dispatch
/// seam, which now normalises the flattened form before the tool sees it
/// (review f-81b42635) and so has to say it on the tool's behalf.
pub(crate) const FLATTENED_NOTE: &str =
    "NOTE: files was sent flattened; the shape is {\"files\":[{\"path\":...,\"ops\":[...]}]}";

/// Plan f89fd63d step 4 (c): the model sometimes sends a multi_edit call
/// "flattened" — the ops of one file directly as `files` items with the
/// target `path` beside them:
///
/// `{"files":[{"old_string":…,"new_string":…}], "path":"src/a.rs"}`
///
/// Rewrite that to the declared `files:[{path, ops:[…]}]`: every bare op
/// joins the top-level path, an item that carries its own `path` joins that
/// path, and consecutive items of the same path stay in order in one entry.
/// Returns `true` when the call was repaired (the success output then says
/// so). A shape that is not a clean flat form — an item with `ops`, or a
/// bare op with no top-level path — is left untouched for the caller's
/// argument error.
pub(crate) fn normalize_flattened_files(args: &mut serde_json::Value) -> bool {
    let Some(args_obj) = args.as_object_mut() else {
        return false;
    };
    let top_path = match args_obj.get("path") {
        Some(value) => match value.as_str() {
            Some(path) => Some(path.to_string()),
            None => return false,
        },
        None => None,
    };
    let items = match args_obj.get("files").and_then(|files| files.as_array()) {
        Some(items) if !items.is_empty() => items.clone(),
        _ => return false,
    };
    let mut groups: Vec<(String, Vec<serde_json::Value>)> = Vec::new();
    for item in items {
        let Some(item_obj) = item.as_object() else {
            return false;
        };
        if item_obj.contains_key("ops") {
            return false;
        }
        let is_op = item_obj.contains_key("new_string") || item_obj.contains_key("from_read");
        if !is_op {
            return false;
        }
        let item_path = match item_obj.get("path") {
            Some(value) => match value.as_str() {
                Some(path) => Some(path.to_string()),
                None => return false,
            },
            None => None,
        };
        let path = match item_path.or_else(|| top_path.clone()) {
            Some(path) => path,
            None => return false,
        };
        let mut op = item_obj.clone();
        op.remove("path");
        match groups.last_mut() {
            Some((group_path, ops)) if *group_path == path => {
                ops.push(serde_json::Value::Object(op));
            }
            _ => groups.push((path, vec![serde_json::Value::Object(op)])),
        }
    }
    let files: Vec<serde_json::Value> = groups
        .into_iter()
        .map(|(path, ops)| json!({"path": path, "ops": ops}))
        .collect();
    args_obj.insert("files".to_string(), serde_json::Value::Array(files));
    // The hoisted path has moved into the file entry it belonged to.
    if top_path.is_some() {
        args_obj.remove("path");
    }
    true
}

#[async_trait]
impl Tool for MultiEditTool {
    fn name(&self) -> &str {
        "multi_edit"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Agent
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "multi_edit",
            format!(
                "{} Apply ops to SEVERAL files ATOMICALLY: nothing is written \
                 until every file applies cleanly, so a failing op leaves ALL \
                 files untouched. Entries are {{path, ops}}, using file_edit's \
                 ops forms. Returns one combined diff. For several edits to \
                 ONE file, use file_edit with `ops` (same forms, one call).",
                tool_contract::contract(
                    "`files`",
                    "{\"files\":[{\"path\":\"a.rs\",\"ops\":[\"d202-205\"]}]}"
                )
            ),
            json!({
                "type": "object",
                "properties": {
                    "files": {"type": "array", "description": "The files to edit, each with its own ops.", "items": {"type": "object", "properties": {
                        "path": {"type": "string", "description": "Path to the file, relative to the project root."},
                        "ops": {"type": "array", "description": "The ops to apply IN ORDER, in the same forms as file_edit's ops: compact line ops like 'd202-205' or 'r102:text', anchors {old_string, new_string, count?, fuzzy_whitespace?}, or read-receipt cites {from_read, lines, new_string}.", "items": {"anyOf": [{"type": "string"}, {"type": "object", "properties": {"old_string": {"type": "string", "description": "The exact text to find (EOL-agnostic)."}, "new_string": {"type": "string", "description": "The replacement text."}, "count": {"type": "integer", "description": "Max occurrences to replace (default 1)."}, "fuzzy_whitespace": {"type": "boolean", "description": "Whitespace-tolerant match (default false)."}, "from_read": {"type": "string", "description": "Read-receipt id from a read_files trailer."}, "lines": {"type": "array", "items": {"type": "integer"}, "description": "The cite's [start, end], 1-indexed inclusive."}}, "required": ["new_string"]}]}}
                    }, "required": ["path", "ops"]}},
                    "artifact_check": {"type": "boolean", "description": "Last resort: false skips the emission-artifact validation for every file (see the rejection message)."}
                },
                "required": ["files"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::NeedsApproval
    }

    fn approval_preview(&self, args: &serde_json::Value) -> Option<ApprovalPreview> {
        // The flattened shape is decoded exactly as `execute` decodes it, so
        // the approval diff shows what will run (plan f89fd63d step 4).
        let mut args = args.clone();
        normalize_flattened_files(&mut args);
        let args: MultiEditArgs = serde_json::from_value(args).ok()?;
        self.prepare_for_approval(&args).ok()
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        // Backlog 05a0905f: capture the received-arguments note while the
        // raw Value is still alive — the arg-shape validators
        // (validate_files) run post-parse, so this is the only place the
        // bytes the executor received are still visible. Without it the
        // bare "ops is required" is blind-retryable: the model believes
        // it sent the payload, so it re-emits the identical truncated
        // call, one full round-trip per retry.
        let received_note =
            crate::tool::error_message::received_truncation_note(&args);
        // Plan f89fd63d step 4 (c): a flattened call (bare ops with the target
        // path beside them) is decoded into the declared shape here, before
        // serde — the same rewrite the approval preview applies.
        let mut args = args;
        let flattened = normalize_flattened_files(&mut args);
        let args: MultiEditArgs = match serde_json::from_value(args.clone()) {
            Ok(a) => a,
            Err(e) => {
                return ToolResult::error(
                    crate::tool::error_message::sanitize_arguments_error_with(
                        self.name(), &e, &args,
                    ),
                )
            }
        };
        let sandbox = self.sandbox.clone();
        // Offload the blocking validate + read + write onto the blocking pool
        // (Perf H1, the file_edit shape). Every prepare runs before the first
        // write: that ordering IS the atomicity guarantee.
        tokio::task::spawn_blocking(move || {
            let prepared = match prepare_files(&sandbox, &args, &received_note) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(format!("{e}")),
            };
            // Every file prepared — only now write. A write-phase failure (an
            // I/O error, never an op failure) reports exactly which files were
            // written, calls the failed file out on its own, and claims only
            // the untouched tail byte-identical.
            let mut written: Vec<String> = Vec::with_capacity(prepared.len());
            for (idx, file) in prepared.iter().enumerate() {
                if let Err(e) = std::fs::write(&file.validated, &file.new_content) {
                    return ToolResult::error(write_failure_message(
                        &prepared,
                        idx,
                        &written,
                        &e,
                    ));
                }
                // The bytes are on disk — record the write against every read
                // receipt of this file (one call per file written), so a later
                // from_read cite in that read's numbering is translated
                // through it (plan f89fd63d step 2).
                crate::tool::agent::read_registry::note_write(
                    &file.validated,
                    &file.original_content,
                    &file.new_content,
                );
                written.push(file.path.clone());
            }
            let mut output = String::new();
            for file in &prepared {
                output.push_str(&format!("edited {}\n", file.path));
            }
            for file in &prepared {
                for note in &file.notes {
                    output.push_str(&format!("{}: {note}\n", file.path));
                }
            }
            let mut output = output.trim_end().to_string();
            if flattened {
                // Plan f89fd63d step 4 (c): name the repaired shape once, at
                // the end of the success output, so the model learns the
                // declared form.
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(FLATTENED_NOTE);
            }
            ToolResult {
                success: true,
                output,
                data: Some(json!({
                    "diff": combined_diff(&prepared),
                    "paths": prepared.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
                })),
            }
        })
        .await
        .unwrap_or_else(|e| ToolResult::error(format!("multi edit task failed: {e}")))
    }
}

impl MultiEditTool {
    /// Prepare the call for approval (without applying): every file is
    /// validated, read, and spliced in memory, and the caller gets ONE
    /// combined diff covering every changed file. Does not write to disk.
    pub fn prepare_for_approval(&self, args: &MultiEditArgs) -> Result<ApprovalPreview> {
        // The received-note is execute-only (backlog 05a0905f): a
        // preview arg-shape error is discarded before it reaches the
        // model, so the historical text stays here.
        let prepared = prepare_files(&self.sandbox, args, "")?;
        Ok(ApprovalPreview::MultiDiff {
            paths: prepared.iter().map(|f| f.validated.clone()).collect(),
            diff: truncate_preview(combined_diff(&prepared)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::agent::sandbox::Sandbox;
    use serde_json::json;
    use tempfile::tempdir;

    fn make_tool(root: &Path) -> MultiEditTool {
        MultiEditTool::new(Sandbox::new(root).unwrap())
    }

    #[tokio::test]
    async fn applies_every_file_and_returns_one_combined_diff() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "x\ny\n").unwrap();
        let result = tool
            .execute(json!({
                "files": [
                    {"path": "a.txt", "ops": ["d2"]},
                    {"path": "b.txt", "ops": [{"old_string": "y", "new_string": "Y"}]},
                ]
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nc\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "x\nY\n"
        );
        assert!(result.output.contains("edited a.txt"), "{}", result.output);
        assert!(result.output.contains("edited b.txt"), "{}", result.output);
        let data = result.data.expect("result data");
        let diff = data["diff"].as_str().expect("combined diff");
        assert!(diff.contains("--- a.txt"), "{diff}");
        assert!(diff.contains("--- b.txt"), "{diff}");
        assert_eq!(data["paths"].as_array().map(|p| p.len()), Some(2));
    }

    /// Plan f89fd63d step 4 (c), simFactories01[439]: the model sent the ops
    /// of one file directly as `files` items with the target `path` beside
    /// them. The flattened form applies, and the success output names the
    /// declared shape once at the end.
    #[tokio::test]
    async fn multi_edit_flattened_ops_with_top_level_path_applies() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let result = tool
            .execute(json!({
                "files": [
                    {"old_string": "b", "new_string": "B"},
                    {"old_string": "c", "new_string": "C"},
                ],
                "path": "a.txt"
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nB\nC\n"
        );
        assert!(
            result.output.ends_with(
                "NOTE: files was sent flattened; the shape is {\"files\":[{\"path\":...,\"ops\":[...]}]}"
            ),
            "{}",
            result.output
        );
    }

    /// Plan f89fd63d step 4 (c): items that carry their own `path` group into
    /// one entry per path, consecutive items of a path staying in order.
    #[tokio::test]
    async fn multi_edit_items_with_own_path_are_grouped() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "x\ny\n").unwrap();
        let result = tool
            .execute(json!({
                "files": [
                    {"path": "a.txt", "old_string": "a", "new_string": "A"},
                    {"path": "a.txt", "old_string": "b", "new_string": "B"},
                    {"path": "b.txt", "old_string": "x", "new_string": "X"},
                ]
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "A\nB\nc\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "X\ny\n"
        );
        let data = result.data.expect("result data");
        assert_eq!(
            data["paths"],
            json!(["a.txt", "b.txt"]),
            "one entry per path, in order"
        );
    }

    /// THE atomicity regression: the second file's op fails, so the FIRST
    /// file's edit — which prepared fine — must not be written either. Every
    /// file stays byte-identical on disk.
    #[tokio::test]
    async fn a_failing_op_leaves_every_file_byte_identical() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let a_before = "a\nb\nc\n";
        let b_before = "x\ny\n";
        std::fs::write(dir.path().join("a.txt"), a_before).unwrap();
        std::fs::write(dir.path().join("b.txt"), b_before).unwrap();
        let result = tool
            .execute(json!({
                "files": [
                    {"path": "a.txt", "ops": ["d1"]},
                    {"path": "b.txt", "ops": ["d9"]},
                ]
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(result.output.contains("files[1] 'b.txt'"), "{}", result.output);
        assert!(
            result.output.contains("past the end of the file"),
            "{}",
            result.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            a_before
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            b_before
        );
    }

    #[tokio::test]
    async fn twenty_op_net_zero_array_applies_through_both_tools() {
        // Acceptance (backlog 08d2125d): a 20-op array with a net-zero
        // delimiter delta applies — through file_edit AND multi_edit, with
        // both producing byte-identical content (the parity proof).
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let src = r#"fn main() {
    let a = 1;
    let b = 2;
    let c = 3;
    let d = 4;
    let e = 5;
    let f = 6;
    let g = 7;
    let h = 8;
    let i = 9;
    let j = 10;
    let k = 11;
    let l = 12;
    let m = 13;
    let n = 14;
    let o = 15;
    let p = 16;
    let q = 17;
    let r = 18;
    let s = 19;
    let t = 20;
}
"#;
        // 20 ops, mixed verbs: 6 descending inserts (below the r-targets, so
        // numbering stays put), 10 replacing r-ops, 4 descending d-ops.
        let ops = json!([
            "i21:    // tail note",
            "i19:    // note after r",
            "i17:    // note after p",
            "i15:    // note after n",
            "i13:    // note after l",
            "i11:    // note after j",
            "r2:    let a = scale(a_raw, 1) + a_offset;",
            "r3:    let b = scale(b_raw, 2) + b_offset;",
            "r4:    let c = scale(c_raw, 3) + c_offset;",
            "r5:    let d = scale(d_raw, 4) + d_offset;",
            "r6:    let e = scale(e_raw, 5) + e_offset;",
            "r7:    let f = scale(f_raw, 6) + f_offset;",
            "r8:    let g = scale(g_raw, 7) + g_offset;",
            "r9:    let h = scale(h_raw, 8) + h_offset;",
            "r10:    let i = scale(i_raw, 9) + i_offset;",
            "r11:    let j = scale(j_raw, 10) + j_offset;",
            "d20",
            "d18",
            "d16",
            "d14",
        ]);
        let fe_args: crate::tool::agent::file_edit::FileEditArgs =
            serde_json::from_value(json!({"path": "a.rs", "ops": ops.clone()})).unwrap();
        let prepared = crate::tool::agent::file_edit::prepare_edit(&fe_args, src)
            .expect("file_edit accepts the net-zero array");
        assert!(
            prepared.new_content.contains("scale(a_raw, 1)"),
            "{}",
            prepared.new_content
        );
        std::fs::write(dir.path().join("a.rs"), src).unwrap();
        let result = tool
            .execute(json!({"files": [{"path": "a.rs", "ops": ops}]}))
            .await;
        assert!(result.success, "{}", result.output);
        let written = std::fs::read_to_string(dir.path().join("a.rs")).unwrap();
        assert_eq!(
            written, prepared.new_content,
            "both tools apply the array byte-identically"
        );
    }

    #[tokio::test]
    async fn artifact_check_false_is_the_escape_hatch() {
        // Backlog 08d2125d: the guard rejects a growing delimiter balance by
        // default (naming the offending op); artifact_check=false applies
        // the same array — the explicit last-resort opt-out.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.rs"), "fn f() {\n    a();\n}\n").unwrap();
        let result = tool
            .execute(json!({
                "files": [{"path": "a.rs", "ops": ["r3:    } else {"]}]
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("unbalanced delimiters"),
            "{}",
            result.output
        );
        assert!(result.output.contains("ops[0]"), "{}", result.output);
        let result = tool
            .execute(json!({
                "files": [{"path": "a.rs", "ops": ["r3:    } else {"]}],
                "artifact_check": false
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            "fn f() {\n    a();\n    } else {\n"
        );
    }

    #[tokio::test]
    async fn a_growing_delta_is_rejected_by_both_tools_with_the_op_named() {
        // Parity (backlog 08d2125d): the SAME +1-delta array is rejected by
        // both tools, and both name the offending op and the deficit numbers.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let src = "fn main() {\n    let alpha = 1;\n}\n";
        let ops = json!(["r2:    if enabled {"]);
        let fe_args: crate::tool::agent::file_edit::FileEditArgs =
            serde_json::from_value(json!({"path": "a.rs", "ops": ops.clone()})).unwrap();
        let err = crate::tool::agent::file_edit::prepare_edit(&fe_args, src)
            .expect_err("file_edit rejects the growth")
            .to_string();
        assert!(err.contains("ops[0]"), "{err}");
        assert!(err.contains("0 → 1"), "{err}");
        std::fs::write(dir.path().join("a.rs"), src).unwrap();
        let result = tool
            .execute(json!({"files": [{"path": "a.rs", "ops": ops}]}))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(result.output.contains("ops[0]"), "{}", result.output);
        assert!(result.output.contains("0 → 1"), "{}", result.output);
        // Atomicity: the rejected call left the file untouched.
        assert_eq!(std::fs::read_to_string(dir.path().join("a.rs")).unwrap(), src);
    }

    #[tokio::test]
    async fn crlf_files_keep_their_own_style() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\r\nb\r\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "x\ny\n").unwrap();
        let result = tool
            .execute(json!({
                "files": [
                    {"path": "a.txt", "ops": ["i1:X"]},
                    {"path": "b.txt", "ops": ["i1:X"]},
                ]
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\r\nX\r\nb\r\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "x\nX\ny\n"
        );
    }

    #[tokio::test]
    async fn rejects_bad_shapes_before_any_write() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\n").unwrap();
        for (args, needle) in [
            (json!({"files": []}), "files is empty"),
            // An exact duplicate AND an equivalent spelling of the same file
            // (`./a.txt` canonicalizes to `a.txt`): both are one target, and
            // letting them through would silently drop the first entry's
            // edit (last write wins — review L2).
            (
                json!({"files": [
                    {"path": "a.txt", "ops": ["d1"]},
                    {"path": "a.txt", "ops": ["d2"]},
                ]}),
                "appears twice",
            ),
            (
                json!({"files": [
                    {"path": "a.txt", "ops": ["d1"]},
                    {"path": "./a.txt", "ops": ["d2"]},
                ]}),
                "appears twice",
            ),
            (json!({"files": [{"path": "a.txt", "ops": []}]}), "ops is empty"),
            (json!({"files": [{"path": "a.txt"}]}), "ops is required"),
            (json!({}), "files is required"),
        ] {
            let result = tool.execute(args).await;
            assert!(!result.success, "{}", result.output);
            assert!(result.output.contains(needle), "{}", result.output);
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nb\n"
        );
    }

    #[tokio::test]
    async fn arg_shape_rejections_carry_received_bytes_context() {
        // Backlog 05a0905f regression (plan 81a1b70d): an arg-shape
        // rejection used to be bare ("ops is required") — on a truncated
        // payload the model blind-retried the identical call and failed
        // identically, burning a full round-trip per retry. The rejection
        // must show what the executor actually received (byte count +
        // keys) plus the truncation remedy, so one rejection is enough
        // for the model to recover.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\n").unwrap();
        for (args, needle) in [
            (json!({}), "files is required"),
            (json!({"files": [{"path": "a.txt"}]}), "ops is required"),
        ] {
            let result = tool.execute(args).await;
            assert!(!result.success, "{}", result.output);
            // The pinned leading text stays (see
            // rejects_bad_shapes_before_any_write):
            assert!(result.output.contains(needle), "{}", result.output);
            // …and the received-bytes context + remedy are new:
            assert!(result.output.contains("received"), "{}", result.output);
            assert!(result.output.contains("bytes"), "{}", result.output);
            assert!(result.output.contains("re-emit"), "{}", result.output);
        }
    }

    #[tokio::test]
    async fn from_read_ops_items_resolve_against_one_receipt() {
        // Backlog 3fdc605f (plan 5a21fc8f): a from_read anchor item —
        // {from_read, lines, new_string} — resolves server-side against
        // the receipt minted by a prior read_files call; two items cite
        // the SAME receipt at disjoint ranges, and the verbatim bytes
        // never ride the payload (the emission-truncation surface
        // shrinks with them). Red-first: today the item fails EditItem
        // deserialization (old_string required), and no receipt is
        // minted at all.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\nd\ne\n").unwrap();
        let read = crate::tool::agent::read_files::ReadFilesTool::new(
            crate::tool::agent::sandbox::Sandbox::new(dir.path()).unwrap(),
        );
        let read_result = read.execute(json!({"files": [{"path": "a.txt"}]})).await;
        assert!(read_result.success, "{}", read_result.output);
        let id = read_result
            .output
            .lines()
            .find(|l| l.contains("[read receipt "))
            .and_then(|l| l.split("[read receipt ").nth(1))
            .and_then(|rest| rest.split([' ', ']']).next())
            .unwrap_or_else(|| panic!("read must mint a receipt: {}", read_result.output));
        let result = tool
            .execute(json!({"files": [{"path": "a.txt", "ops": [
                {"from_read": id, "lines": [2, 2], "new_string": "B"},
                {"from_read": id, "lines": [5, 5], "new_string": "E"},
            ]}]}))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nB\nc\nd\nE\n"
        );
    }

    #[tokio::test]
    async fn multi_edit_write_shifts_receipts_for_a_later_file_edit() {
        // Plan f89fd63d step 2 (evidence: simFactories01 messages 211 ->
        // 213): a multi_edit write ABOVE the cited lines must move the read
        // receipt's numbers too, so a later file_edit cite resolves in read
        // coordinates instead of failing "line N changed since read".
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        let read = crate::tool::agent::read_files::ReadFilesTool::new(
            crate::tool::agent::sandbox::Sandbox::new(dir.path()).unwrap(),
        );
        let read_result = read.execute(json!({"files": [{"path": "a.txt"}]})).await;
        assert!(read_result.success, "{}", read_result.output);
        let id = read_result
            .output
            .lines()
            .find(|l| l.contains("[read receipt "))
            .and_then(|l| l.split("[read receipt ").nth(1))
            .and_then(|rest| rest.split([' ', ']']).next())
            .unwrap_or_else(|| panic!("read must mint a receipt: {}", read_result.output));
        let multi = make_tool(dir.path());
        let written = multi
            .execute(json!({"files": [{"path": "a.txt", "ops": ["i2:NEW1\nNEW2"]}]}))
            .await;
        assert!(written.success, "{}", written.output);
        // The read served l4 as line 4; it sits at line 6 now.
        let edit = crate::tool::agent::file_edit::FileEditTool::new(
            crate::tool::agent::sandbox::Sandbox::new(dir.path()).unwrap(),
        );
        let cite = edit
            .execute(json!({
                "path": "a.txt", "from_read": id, "lines": [4, 4], "new_string": "L4"
            }))
            .await;
        assert!(cite.success, "multi_edit's write must shift the receipt: {}", cite.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "l1\nl2\nNEW1\nNEW2\nl3\nL4\nl5\n"
        );
    }

    #[tokio::test]
    async fn refuses_protected_paths_and_escapes_without_writing() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        // `.coding/knowledge/**` is protected state (memory_amend is its
        // sanctioned writer) — the file tools must refuse it.
        std::fs::create_dir_all(dir.path().join(".coding").join("knowledge")).unwrap();
        let protected = dir.path().join(".coding").join("knowledge").join("note.md");
        std::fs::write(&protected, "keep\n").unwrap();
        let result = tool
            .execute(json!({"files": [{"path": ".coding/knowledge/note.md", "ops": ["d1"]}]}))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(result.output.contains("protected"), "{}", result.output);
        assert_eq!(std::fs::read_to_string(&protected).unwrap(), "keep\n");
        let result = tool
            .execute(json!({"files": [{"path": "../escape.txt", "ops": ["d1"]}]}))
            .await;
        assert!(!result.success, "{}", result.output);
    }

    #[tokio::test]
    async fn missing_file_steers_to_file_write() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"files": [{"path": "nope.txt", "ops": ["d1"]}]}))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(result.output.contains("does not exist"), "{}", result.output);
        assert!(result.output.contains("file_write"), "{}", result.output);
    }

    #[test]
    fn approval_preview_carries_every_path_and_one_diff() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "x\ny\n").unwrap();
        let args: MultiEditArgs = serde_json::from_value(json!({
            "files": [
                {"path": "a.txt", "ops": ["d1"]},
                {"path": "b.txt", "ops": [{"old_string": "y", "new_string": "Y"}]},
            ]
        }))
        .expect("args parse");
        match tool.prepare_for_approval(&args).expect("preview") {
            ApprovalPreview::MultiDiff { paths, diff } => {
                assert_eq!(paths.len(), 2, "{paths:?}");
                assert!(diff.contains("--- a.txt"), "{diff}");
                assert!(diff.contains("--- b.txt"), "{diff}");
            }
            other => panic!("expected MultiDiff, got {other:?}"),
        }
        // The preview is pure — nothing was written.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nb\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "x\ny\n"
        );
    }

    /// L3 regression: the write-phase failure report must call the FAILED
    /// file out on its own (a partial write may have truncated it) and claim
    /// only the tail AFTER it byte-identical. Slicing at the failed index —
    /// the old `prepared[written.len()..]` — listed the failed file itself
    /// under "not written (byte-identical)".
    #[test]
    fn write_failure_message_excludes_the_failed_file_from_not_written() {
        let file = |path: &str| PreparedFile {
            path: path.to_string(),
            validated: PathBuf::from(path),
            diff: String::new(),
            original_content: String::new(),
            new_content: String::new(),
            notes: Vec::new(),
        };
        let prepared = vec![file("a.txt"), file("b.txt"), file("c.txt")];
        let written = vec!["a.txt".to_string()];
        let err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let msg = write_failure_message(&prepared, 1, &written, &err);
        assert!(msg.contains("'b.txt' may be truncated/partial"), "{msg}");
        assert!(
            msg.contains(r#"not written (byte-identical): ["c.txt"]"#),
            "{msg}"
        );
        assert!(
            !msg.contains(r#"not written (byte-identical): ["b.txt""#),
            "the failed file must not be claimed byte-identical: {msg}"
        );
        assert!(msg.contains(r#"written: ["a.txt"]"#), "{msg}");
        assert!(msg.contains("denied"), "{msg}");
    }

    #[test]
    fn schema_and_metadata() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        assert_eq!(tool.name(), "multi_edit");
        assert_eq!(tool.category(), ToolCategory::Agent);
        assert_eq!(tool.safety(), SafetyLevel::NeedsApproval);
        let schema = tool.schema();
        assert_eq!(schema.name, "multi_edit");
        assert!(
            schema.description.contains("`files`"),
            "{}",
            schema.description
        );
        assert!(
            schema.description.contains("file_edit"),
            "{}",
            schema.description
        );
        // Plan 892de584: the description points several edits to ONE file at
        // file_edit's `ops` batch instead of reading as "one file per call".
        assert!(
            schema
                .description
                .contains("For several edits to ONE file, use file_edit with `ops`"),
            "{}",
            schema.description
        );
        assert_eq!(schema.parameters["required"], json!(["files"]));
        let entry = &schema.parameters["properties"]["files"]["items"];
        assert_eq!(entry["required"], json!(["path", "ops"]));
        assert!(
            entry["properties"]["ops"]["items"]["anyOf"].is_array(),
            "{entry}"
        );
    }
}
