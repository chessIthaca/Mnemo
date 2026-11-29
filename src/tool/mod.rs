// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The tool system — three categories share one `Tool` trait.
//!
//! - **Agent tools** (`file_read`, `file_edit`, `file_write`, `shell`, `search`, `git`)
//!   do the coding work. Gated by workflow state.
//! - **Workflow tools** (`create_plan`, `update_plan`, `complete_step`, `abandon_plan`) drive the plan lifecycle.
//! - **Memory tools** (`memory_write`, `memory_recall`, `memory_consolidate`) are
//!   always available regardless of workflow state.
//! - **Browser tools** (`offscreen_browser_navigate`, `offscreen_browser_screenshot`,
//!   `offscreen_browser_console`, ...) drive the headless debug browser; reads are
//!   visible everywhere, mutations are approval-gated.

pub mod agent;
#[cfg(feature = "browser")]
pub mod browser;
pub mod error_message;
pub mod memory;
pub mod steering;

use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider::{ApprovalPreview, Capabilities, ToolSchema};

/// A tool's category — determines how it's gated by the workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCategory {
    /// Coding tools (`read_files`, `shell`, etc.).
    Agent,
    /// Plan-lifecycle tools (`create_plan`, `complete_step`).
    Workflow,
    /// Four-tier memory tools — always available.
    Memory,
    /// Headless-browser debugging tools (`offscreen_browser_navigate`,
    /// `offscreen_browser_screenshot`, ...).
    Browser,
}

/// Whether a tool runs automatically or needs human approval.
///
/// Serde since 3c — a [`HostToolSpec`](crate::headless::HostToolSpec)
/// carries it on the wire (snake_case: `auto_run` / `needs_approval`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyLevel {
    /// Runs without prompting (read-only tools).
    AutoRun,
    /// Requires explicit approval before executing (mutations).
    NeedsApproval,
}

/// The result of executing a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    /// Whether the tool call succeeded.
    pub success: bool,
    /// The output (or error message) as a string.
    pub output: String,
    /// Optional structured data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ToolResult {
    /// A successful result with text output.
    pub fn success(output: impl Into<String>) -> Self {
        Self {
            success: true,
            output: output.into(),
            data: None,
        }
    }

    /// A failed result with an error message.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            success: false,
            output: message.into(),
            data: None,
        }
    }

    /// Attach structured `data` to this result, returning `self` for chaining.
    /// Used by tools that want to surface machine-readable fields alongside
    /// their text output (e.g. a written file path).
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// A parsed tool call from the LLM.
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// The tool-call id assigned by the model.
    pub id: String,
    /// The tool name.
    pub name: String,
    /// The arguments as a JSON value (already parsed).
    pub arguments: Value,
}

/// Which child stream a partial-output chunk came from.
///
/// Carried by [`OutputSink`] emissions and by the
/// `AgentEvent::ToolOutputDelta` / `SerializableAgentEvent::ToolOutputDelta`
/// wire form, so the UI can label stdout separately from stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutputStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// The callback a live [`OutputSink`] wraps: one partial chunk on one
/// stream, shared by reference across a call's reader tasks (hence
/// `Arc<dyn Fn>` + `Clone` rather than an `FnMut` trait object).
pub type OutputSinkFn = std::sync::Arc<dyn Fn(ToolOutputStream, &str) + Send + Sync>;

/// Per-call sink for PARTIAL tool output — the live view of a call that is
/// still running (user request 2027-01-16: a long `shell` command showed
/// nothing until it exited).
///
/// DISPLAY-ONLY by construction: what the sink carries never reaches the
/// model, and it never replaces the [`ToolResult`]. A tool must return exactly
/// the result it would return with [`OutputSink::none`] — the dispatch
/// layer's byte-identical-result contract. A sink backed by a bounded channel
/// may DROP a chunk when its consumer is behind; that costs live-view pixels,
/// never correctness.
///
/// Shared by reference across a call's reader tasks, hence `Arc<dyn Fn>` +
/// `Clone` rather than an `FnMut` trait object.
#[derive(Clone)]
pub struct OutputSink(Option<OutputSinkFn>);

impl OutputSink {
    /// A sink that discards everything — for a call nobody is watching
    /// (direct [`Tool::execute`], unit tests, a headless sub-agent).
    pub fn none() -> Self {
        Self(None)
    }

    /// Wrap `emit` as a live sink.
    pub fn new(emit: impl Fn(ToolOutputStream, &str) + Send + Sync + 'static) -> Self {
        Self(Some(std::sync::Arc::new(emit)))
    }

    /// Forward one partial chunk. Chunks arrive in per-stream order; the sink
    /// does not coalesce — throttling belongs to the tool that owns the child.
    pub fn emit(&self, stream: ToolOutputStream, text: &str) {
        if let Some(emit) = &self.0 {
            emit(stream, text);
        }
    }

    /// Whether anyone is listening. Callers should NOT branch on this to
    /// change what they return — one code path keeps the streamed and
    /// non-streamed results identical.
    pub fn is_active(&self) -> bool {
        self.0.is_some()
    }
}

/// Deserialize a field that strict-mode schemas advertise as nullable:
/// `null` — the strict-mode representation of "no value" — maps to
/// `Default::default()`, a present value deserializes normally, and
/// absence still falls back to `#[serde(default)]`.
///
/// Strict-mode normalization (plan 21118961) widens every schema-optional
/// property to `type: ["T", "null"]` and marks it required, so the
/// provider emits the key on EVERY call — with `null` when the model has
/// no value for it. A bare `#[serde(default)]` only fires on ABSENCE, so
/// a non-`Option` field would reject the very `null` strict mode forces
/// (review HIGH 1). Pair this with
/// `#[serde(default, deserialize_with = "null_to_default")]` on such
/// fields — the STRICT_TOOLS' optional `String`/`bool`/enum fields.
pub(crate) fn null_to_default<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    let opt = Option::<T>::deserialize(de)?;
    Ok(opt.unwrap_or_default())
}

/// Drop the literal string `"null"` from OPTIONAL properties of a tool
/// call's arguments (backlog 9118714a).
///
/// Some transports stringify an explicit JSON `null` for a string- or
/// enum-typed parameter into the literal string `"null"` — the model's "no
/// value" arrives as a value, breaking enum validation, tripping
/// mutual-exclusion checks, and silently corrupting data (a plan `title`
/// literally set to "null"; `git checkout null`). Integer/array/boolean
/// parameters pass `null` through cleanly; the stringification is specific
/// to string/enum fields. The same artifact appears when an omitted
/// optional property is auto-filled with `null` and then stringified.
///
/// The defense is keyed on OPTIONALITY, not on advertised nullability: a
/// property absent from the schema's `required` list gets its `"null"`
/// string dropped — absence is the canonical unset, and `Option<T>` fields
/// and `#[serde(default, deserialize_with = "null_to_default")]` fields map
/// absence and `null` to the same "not provided". A REQUIRED property keeps
/// the string: the model must supply a real value there, and `"null"` is a
/// genuine error the repeat-failure circuit breaker can correct. No tool
/// parameter legitimately wants the literal string `"null"` — the
/// `spawn_agent` model fix (backlog 3e6f7887) established the same
/// precedent: no configured model is ever named "null". One accepted
/// exception (review LOW-2): `file_edit` anchors — file content can
/// legitimately be exactly `null` (e.g. a JS→C++ port). The dropped
/// anchor surfaces as the tool's empty-old_string error, which names the
/// batch-mode and use_regex workarounds — a self-correcting trap, not
/// silent corruption. The mirror case (round-2 LOW-1): a genuine
/// `new_string` of exactly `"null"` is dropped too, and an empty
/// `new_string` deletes the anchor — a wrong write with no error signal,
/// visible only in the returned diff; use batch mode (per-item
/// `new_string` is required, never dropped) or include surrounding
/// context in the replacement.
///
/// JSON `null` is deliberately NOT touched: every optional field in the
/// tool surface deserializes it natively (`Option<T>`) or via
/// [`null_to_default`]; only the stringified form needs repair.
///
/// The walk mirrors `normalize_in_place` (`src/provider/strict.rs`): it
/// recurses into `anyOf`/`oneOf`/`allOf` branches, `items` (single schema
/// or draft-04 tuple), and nested `properties`, so batch items
/// (`file_edit.edits[]`) and step objects (`create_plan.steps[]`) get the
/// same treatment. Properties the schema does not know are left alone.
pub(crate) fn drop_stringified_nulls(schema: &Value, args: &mut Value) {
    sanitize_stringified_nulls(schema, args);
}

/// The recursive worker behind [`drop_stringified_nulls`].
fn sanitize_stringified_nulls(schema: &Value, args: &mut Value) {
    // Union branches: recurse into each — a drop only fires when SOME branch
    // declares the property optional, and a property optional in one branch
    // is unset-able for the value as a whole.
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(branches)) = schema.get(key) {
            for branch in branches {
                sanitize_stringified_nulls(branch, args);
            }
        }
    }
    // Array items: a single schema, or (draft-04 style) a tuple of them.
    if let Some(items) = schema.get("items") {
        match items {
            Value::Array(schemas) => {
                if let Value::Array(arr) = args {
                    for (s, a) in schemas.iter().zip(arr.iter_mut()) {
                        sanitize_stringified_nulls(s, a);
                    }
                }
            }
            single => {
                if let Value::Array(arr) = args {
                    for a in arr.iter_mut() {
                        sanitize_stringified_nulls(single, a);
                    }
                }
            }
        }
    }
    let Some(Value::Object(props)) = schema.get("properties") else {
        return;
    };
    let required: std::collections::HashSet<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let Some(args_obj) = args.as_object_mut() else {
        return;
    };
    let mut drops: Vec<String> = Vec::new();
    for (name, value) in args_obj.iter_mut() {
        let Some(prop_schema) = props.get(name) else {
            continue;
        };
        if !required.contains(name.as_str()) && value.as_str() == Some("null") {
            drops.push(name.clone());
        } else {
            sanitize_stringified_nulls(prop_schema, value);
        }
    }
    for name in drops {
        args_obj.remove(&name);
    }
}

/// Backlog c19ec2ff (c): parse a sequence-typed argument that arrived as
/// one stringified JSON value — the same transport degradation class that
/// produces the "null" artifact [`drop_stringified_nulls`] cleans. On
/// success returns the parsed elements; on failure returns the 0-based
/// ABSOLUTE byte position of serde's error in the delivered string (0
/// when the payload parses to another JSON kind) plus the reason, so
/// callers can point the model at the exact spot instead of getting a
/// re-emitted identical payload.
///
/// Review L1 (plan 7446b6dc round 1): the UN-trimmed string is parsed —
/// serde skips leading whitespace itself, so positions stay absolute
/// (trimming shifted them) — and serde's line-relative column is
/// converted to the absolute offset, so multi-line payloads point at
/// the real defect, not a byte of the wrong line.
///
/// A payload that fails only because of stray quotes after numeric values
/// (observed on every spec of one call: `{"start_line": 3530"}`) is
/// repaired and parsed; any other failure reports the original position.
pub(crate) fn parse_stringified_sequence(s: &str) -> Result<Vec<Value>, (usize, String)> {
    fn parse(s: &str) -> Result<Vec<Value>, (usize, String)> {
        match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(elements)) => Ok(elements),
            Ok(other) => Err((0, format!("parses to {}, not an array", json_kind(&other)))),
            Err(e) => Err((
                absolute_byte_position(s, e.line(), e.column()),
                e.to_string(),
            )),
        }
    }
    parse(s).or_else(|err| match drop_stray_quotes_after_numbers(s) {
        Some(repaired) => parse(&repaired).map_err(|_| err),
        None => Err(err),
    })
}

/// Drop each `"` that directly follows an object's numeric value and
/// precedes `,`, `}` or `]` — `{"start_line": 3530"}` becomes
/// `{"start_line": 3530}`. Well-formed JSON never has a quote outside a
/// string right after a number, so a valid payload is never changed.
/// `None` when there was nothing to drop.
pub(crate) fn drop_stray_quotes_after_numbers(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let follows_number_value = |quote: usize| {
        let mut i = quote;
        while i > 0 && (bytes[i - 1].is_ascii_digit() || b".-+eE".contains(&bytes[i - 1])) {
            i -= 1;
        }
        if i == quote || !bytes[quote - 1].is_ascii_digit() {
            return false;
        }
        while i > 0 && bytes[i - 1].is_ascii_whitespace() {
            i -= 1;
        }
        i > 0 && bytes[i - 1] == b':'
    };
    let precedes_delimiter = |quote: usize| {
        bytes[quote + 1..]
            .iter()
            .find(|b| !b.is_ascii_whitespace())
            .is_some_and(|b| b",}]".contains(b))
    };
    let mut out = String::with_capacity(s.len());
    let mut copied = 0;
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_string => i += 1,
            b'"' if in_string => in_string = false,
            b'"' if follows_number_value(i) && precedes_delimiter(i) => {
                out.push_str(&s[copied..i]);
                copied = i + 1;
            }
            b'"' => in_string = true,
            _ => {}
        }
        i += 1;
    }
    (copied > 0).then(|| {
        out.push_str(&s[copied..]);
        out
    })
}

/// Convert serde's 1-based, line-relative `line`/`column` (review L1,
/// plan 7446b6dc round 1: a multi-line stringified payload would
/// otherwise point at a byte within the wrong line) into the 0-based
/// absolute byte offset of the reported spot.
fn absolute_byte_position(s: &str, line: usize, column: usize) -> usize {
    if line <= 1 {
        return column.saturating_sub(1);
    }
    let mut line_start = 0;
    let mut remaining = line;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'\n' {
            remaining -= 1;
            if remaining == 1 {
                line_start = idx + 1;
                break;
            }
        }
    }
    line_start + column.saturating_sub(1)
}

/// The JSON kind name for a parse-repair error message.
fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Object(_) => "an object",
        Value::Array(_) => "an array",
    }
}

/// Whether a property schema declares `kind` — `"type": "object"` or a
/// type union listing it.
fn schema_type_includes(schema: &Value, kind: &str) -> bool {
    match schema.get("type") {
        Some(Value::String(t)) => t == kind,
        Some(Value::Array(types)) => types.iter().any(|t| t.as_str() == Some(kind)),
        _ => false,
    }
}

/// Whether a property schema declares a sequence type — `"type": "array"`
/// or a type union listing it.
fn schema_declares_array(schema: &Value) -> bool {
    schema_type_includes(schema, "array")
}

/// Whether the schema's sequence items are integers — the `lines` shape of
/// a file_edit/multi_edit read cite.
fn schema_declares_integer_array(schema: &Value) -> bool {
    match schema.get("items") {
        Some(Value::Array(schemas)) => {
            schemas.iter().any(|s| schema_type_includes(s, "integer"))
        }
        Some(items) => schema_type_includes(items, "integer"),
        None => false,
    }
}

/// Whether the schema's sequence items are objects — a `files` entry or an
/// `ops` item. An `anyOf`/`oneOf` items schema with an object branch counts
/// (that is how both tools declare `ops`). A bare `"type": "array"` with no
/// `items` does not, so the pinned behaviour for it is unchanged.
fn schema_declares_object_array(schema: &Value) -> bool {
    let declares_object = |s: &Value| {
        schema_type_includes(s, "object")
            || ["anyOf", "oneOf"].iter().any(|key| {
                s.get(key)
                    .and_then(|branches| branches.as_array())
                    .is_some_and(|branches| branches.iter().any(|b| schema_type_includes(b, "object")))
            })
    };
    match schema.get("items") {
        Some(Value::Array(schemas)) => schemas.iter().any(declares_object),
        Some(items) => declares_object(items),
        None => false,
    }
}

/// Plan f89fd63d step 4 (a): a line range delivered as text — `"108, 130"`,
/// `"108-130"`, `"108..130"`, `"108:130"`, `"[108, 130]"`, spaces optional —
/// becomes the integer pair `[108, 130]`. Nothing else is interpreted and
/// the range is NOT validated (order and bounds are the tool's job): a
/// string that is not exactly two integers is left alone.
fn coerce_text_integer_range(text: &str) -> Option<Vec<Value>> {
    let trimmed = text.trim();
    let inner = match trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        Some(inner) => inner.trim(),
        None => trimmed,
    };
    let (start, end) = two_integer_sides(inner)?;
    Some(vec![Value::from(start), Value::from(end)])
}

/// The two integer sides of a text range, split on its separator.
fn two_integer_sides(text: &str) -> Option<(i64, i64)> {
    // Comma, dot-dot and colon cannot be confused with a sign.
    for separator in [",", "..", ":"] {
        if let Some((start, end)) = text.split_once(separator) {
            return Some((
                start.trim().parse::<i64>().ok()?,
                end.trim().parse::<i64>().ok()?,
            ));
        }
    }
    // A dash can start a negative number, so try every cut and take the
    // first that parses on both sides.
    for (idx, _) in text.match_indices('-').filter(|(idx, _)| *idx > 0) {
        let (start, end) = (&text[..idx], &text[idx + 1..]);
        if let (Ok(start), Ok(end)) = (start.trim().parse::<i64>(), end.trim().parse::<i64>()) {
            return Some((start, end));
        }
    }
    None
}

/// The narrow shape coercions of plan f89fd63d step 4, applied to one
/// property value after the clean-array splice ([`repair_stringified_sequences`]):
///
/// - an integer-array property (`lines`) given as a text range becomes the
///   integer pair ([`coerce_text_integer_range`]);
/// - an object-array property (`multi_edit.files`, `file_edit.ops`) given
///   as one object — or a string that cleanly parses to one — becomes a
///   one-element array.
///
/// Nothing else is repaired here: a shape that does not match is left for
/// [`argument_shape_error`] to explain with an example.
fn coerce_array_shape(prop_schema: &Value, value: &mut Value) {
    if !schema_declares_array(prop_schema) {
        return;
    }
    if let Some(text) = value.as_str() {
        if schema_declares_integer_array(prop_schema) {
            if let Some(pair) = coerce_text_integer_range(text) {
                *value = Value::Array(pair);
                return;
            }
        }
        if schema_declares_object_array(prop_schema) {
            if let Ok(obj @ Value::Object(_)) = serde_json::from_str::<Value>(text) {
                *value = Value::Array(vec![obj]);
            }
        }
    } else if schema_declares_object_array(prop_schema) && value.is_object() {
        let obj = std::mem::take(value);
        *value = Value::Array(vec![obj]);
    }
}

/// [`parse_stringified_sequence`] for the seam repair, plus the
/// DOUBLE-encoded shape: the model stringified an already-stringified
/// payload, so the delivered string parses to a string (`"\"[{\\\"path
/// \\\":\\\"a.rs\\\"}]\""`). At most two parse passes — the delivered text,
/// then the string it parses to. A payload quoted three times is left
/// alone, and so is one whose inner text is not an array: the seam's
/// [`argument_shape_error`] names it instead of guessing.
fn parse_sequence_with_double_encoding(s: &str) -> Option<Vec<Value>> {
    if let Ok(elements) = parse_stringified_sequence(s) {
        return Some(elements);
    }
    match serde_json::from_str::<Value>(s) {
        Ok(Value::String(inner)) => parse_stringified_sequence(&inner).ok(),
        _ => None,
    }
}

/// Backlog c19ec2ff (c): repair sequence-typed arguments delivered as one
/// stringified JSON array at the dispatch seam — the same single seam
/// every model-generated call flows through as [`drop_stringified_nulls`]
/// (read_files' `files` was hit 3x in one turn, 2027-01-25, and the
/// generic "an argument must be a sequence, not a string" taught
/// nothing). When the string cleanly parses as a JSON array (or as a
/// string that parses to one — [`parse_sequence_with_double_encoding`])
/// it is spliced in place; unparseable strings and other kinds are left
/// untouched — the tool's own decode (or read_files' positional recovery)
/// names them.
///
/// The walk mirrors [`drop_stringified_nulls`] (`normalize_in_place`,
/// `src/provider/strict.rs`): it recurses into `anyOf`/`oneOf`/`allOf`
/// branches, `items` (single schema or draft-04 tuple), and nested
/// properties, so entries inside arrays (a `multi_edit` file entry's
/// `ops`) get the same repair.
pub(crate) fn repair_stringified_sequences(schema: &Value, args: &mut Value) {
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(branches)) = schema.get(key) {
            for branch in branches {
                repair_stringified_sequences(branch, args);
            }
        }
    }
    if let Some(items) = schema.get("items") {
        match items {
            Value::Array(schemas) => {
                if let Value::Array(arr) = args {
                    for (s, a) in schemas.iter().zip(arr.iter_mut()) {
                        repair_stringified_sequences(s, a);
                    }
                }
            }
            single => {
                if let Value::Array(arr) = args {
                    for a in arr.iter_mut() {
                        repair_stringified_sequences(single, a);
                    }
                }
            }
        }
    }
    let Some(Value::Object(props)) = schema.get("properties") else {
        return;
    };
    let Some(args_obj) = args.as_object_mut() else {
        return;
    };
    for (name, value) in args_obj.iter_mut() {
        let Some(prop_schema) = props.get(name) else {
            continue;
        };
        if schema_declares_array(prop_schema) {
            if let Some(repaired) = value.as_str().and_then(parse_sequence_with_double_encoding) {
                *value = Value::Array(repaired);
            }
        }
        coerce_array_shape(prop_schema, value);
        repair_stringified_sequences(prop_schema, value);
    }
}

/// Plan f89fd63d step 4 (d): after the repair, an array-typed argument that
/// is STILL a string is refused at the dispatch seam with an example-bearing
/// error instead of running the tool and letting it fail on its own decode.
/// Broken JSON is never guessed at — the model's own byte error is named
/// (line, column, and a bounded snippet around it) so the retry is informed.
///
/// The marker `must be a JSON array, but it arrived as a string` is what the
/// Quality tab's shape classifier keys on; `None` when every array-typed
/// property holds an array (or no such property is present).
pub(crate) fn argument_shape_error(tool: &str, schema: &Value, args: &Value) -> Option<String> {
    if let Some(message) = split_key_shape_error(tool, schema, args) {
        return Some(message);
    }
    let (prop, text) = array_string_property(schema, args, "")?;
    let why = match serde_json::from_str::<Value>(&text) {
        Ok(_) => String::new(),
        Err(e) => format!(
            " whose text is not valid JSON either ({e}, near `{}`)",
            near_break(&text, absolute_byte_position(&text, e.line(), e.column()))
        ),
    };
    Some(shape_error_message(tool, &prop, &why))
}

/// Plan f89fd63d step 4 (e): the arguments were split mid-string, so the
/// array landed as an object KEY and the property it belonged to is empty or
/// missing (`{"files":"", "[{…": …}`). Named as the split it is — no repair.
fn split_key_shape_error(tool: &str, schema: &Value, args: &Value) -> Option<String> {
    let args_obj = args.as_object()?;
    args_obj.keys().find(|key| key.starts_with('['))?;
    let props = schema.get("properties")?.as_object()?;
    for (name, prop_schema) in props {
        if !schema_declares_array(prop_schema) {
            continue;
        }
        let orphaned = match args_obj.get(name) {
            None => true,
            Some(Value::String(text)) => text.is_empty(),
            Some(_) => false,
        };
        if orphaned {
            return Some(shape_error_message(
                tool,
                name,
                " (the array was sent as an object key: your arguments were split mid-string)",
            ));
        }
    }
    None
}

/// The first array-typed property that still holds a string, named by its
/// schema path (`lines`, `files[0].ops`). The walk mirrors
/// [`repair_stringified_sequences`] so it looks exactly where the repair
/// looked.
fn array_string_property(schema: &Value, args: &Value, path: &str) -> Option<(String, String)> {
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = schema.get(key).and_then(|b| b.as_array()) {
            for branch in branches {
                if let Some(found) = array_string_property(branch, args, path) {
                    return Some(found);
                }
            }
        }
    }
    if let (Some(items), Value::Array(elements)) = (schema.get("items"), args) {
        let item_schemas: Vec<&Value> = match items {
            Value::Array(schemas) => schemas.iter().collect(),
            single => vec![single; elements.len()],
        };
        for (idx, (item_schema, element)) in item_schemas.iter().zip(elements).enumerate() {
            let item_path = format!("{path}[{idx}]");
            if let Some(found) = array_string_property(item_schema, element, &item_path) {
                return Some(found);
            }
        }
    }
    let props = schema.get("properties")?.as_object()?;
    let args_obj = args.as_object()?;
    for (name, value) in args_obj {
        let Some(prop_schema) = props.get(name) else {
            continue;
        };
        let prop_path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}.{name}")
        };
        if schema_declares_array(prop_schema) {
            if let Some(text) = value.as_str() {
                return Some((prop_path, text.to_string()));
            }
        }
        if let Some(found) = array_string_property(prop_schema, value, &prop_path) {
            return Some(found);
        }
    }
    None
}

/// The argument-shape error text (plan f89fd63d step 4). `why` is empty when
/// the string parses as JSON of the wrong kind; the shape error still names
/// the property and shows a correct call.
fn shape_error_message(tool: &str, prop: &str, why: &str) -> String {
    format!(
        "Error: The tool '{tool}' failed because '{prop}' must be a JSON array, \
         but it arrived as a string{why}. Send the array itself, not a quoted \
         string. A correct call: {}",
        shape_example(tool, prop)
    )
}

/// A correct call for the tool whose argument was refused. `multi_edit` also
/// points at `file_edit` for the common single-file case.
fn shape_example(tool: &str, prop: &str) -> &'static str {
    match (tool, prop) {
        ("multi_edit", _) => {
            r#"{"files":[{"path":"src/a.rs","ops":[{"old_string":"let x = 1;","new_string":"let x = 2;"}]}]} For a change to one file, file_edit is simpler: {"path":"src/a.rs","old_string":"let x = 1;","new_string":"let x = 2;"}"#
        }
        ("file_edit", "lines") => {
            r#"{"path":"src/a.rs","from_read":"r12","lines":[108,130],"new_string":"..."}"#
        }
        ("file_edit", _) => {
            r#"{"path":"src/a.rs","ops":[{"old_string":"let x = 1;","new_string":"let x = 2;"}]}"#
        }
        _ => " (see the tool's schema)",
    }
}

/// About 40 characters around `pos`, escaped onto one line — the bounded
/// "near" diagnostic in the argument-shape error.
fn near_break(text: &str, pos: usize) -> String {
    let mut pos = pos.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    let start = text[..pos]
        .char_indices()
        .rev()
        .nth(19)
        .map(|(idx, _)| idx)
        .unwrap_or(0);
    let end = text[pos..]
        .char_indices()
        .nth(20)
        .map(|(idx, _)| pos + idx)
        .unwrap_or(text.len());
    text[start..end].chars().flat_map(char::escape_debug).collect()
}

/// The trait every tool implements.
#[async_trait]
pub trait Tool: Send + Sync {
    /// The tool name (matches the schema name).
    fn name(&self) -> &str;

    /// The tool category.
    fn category(&self) -> ToolCategory;

    /// The JSON schema for this tool.
    fn schema(&self) -> ToolSchema;

    /// Whether this tool needs approval.
    fn safety(&self) -> SafetyLevel;

    /// Whether this tool must ALWAYS show the interactive approval prompt,
    /// even under `SafetyMode::Autonomous` or a matching safety rule.
    ///
    /// Argument-aware: a tool may need to force the interactive approval
    /// prompt only for *some* of its invocations. The canonical case is the
    /// `git` tool, which is one tool with many subcommands — `git status` is a
    /// harmless read, but `git merge` / `git push` land commits on `main` or
    /// push to a remote and must therefore always go through the approval
    /// gate, regardless of the active safety mode or any matching safety rule.
    ///
    /// The dispatch layer consults this before applying either bypass; the
    /// prompt is forced when this returns `true`. Default `false` — most
    /// tools are uniform and rely on the active safety mode alone.
    fn never_auto_for(&self, _args: &serde_json::Value) -> bool {
        false
    }

    /// Build a pure (no side-effect) approval preview for this call, if any.
    ///
    /// Called by the agent dispatch layer **before** emitting
    /// `ApprovalRequest`, so the UI can show a Rust-side unified diff / new-file
    /// payload instead of reconstructing from raw args. Default `None` — only
    /// file mutation tools override this. Failures are swallowed by the caller
    /// (preview is best-effort; approval still proceeds with args alone).
    fn approval_preview(&self, _args: &Value) -> Option<ApprovalPreview> {
        None
    }

    /// Whether this tool can actually do its job right now.
    ///
    /// Consulted per turn by [`ToolRegistry::schemas`]: an unavailable tool is
    /// left out of the `tools` array entirely, so the model never spends
    /// context on — or reaches for — a tool whose only possible outcome is a
    /// "not configured" error. This is a RUNTIME check, not a registration
    /// one: the tool stays in the registry and becomes visible again on the
    /// next turn once its dependency is configured, so a Settings toggle
    /// still takes effect live without rebuilding any registry.
    ///
    /// Default `true` — only tools with an optional external dependency
    /// (a vision model, an opt-in debug endpoint) override it.
    fn available(&self) -> bool {
        true
    }

    /// The progressive-disclosure group this tool belongs to, if any.
    ///
    /// A tool in a group is NOT advertised until the agent asks for the group
    /// by name via `load_tools`. Until then the group costs one line in the
    /// stable head's index instead of a full schema per tool — the browser
    /// family alone is ten schemas (~900 tokens) that a typical coding turn
    /// never calls.
    ///
    /// The trade-off is one extra round-trip the first time a group is
    /// actually needed, and one prompt-cache invalidation when the array
    /// grows. Both are paid once per session per group, which is why only
    /// *occasional* families are grouped: anything the agent reaches for on a
    /// normal turn (files, search, git, memory, plans) stays always-on.
    ///
    /// Default `None` — always advertised.
    fn deferred_group(&self) -> Option<&str> {
        None
    }

    /// The host-tool marker (G2, §5.9.2): `None` (the default) — a normal
    /// kernel tool, executed in-process via [`Tool::execute`]. `Some(ms)` —
    /// a **host tool** whose execution lives outside the kernel: dispatch
    /// never calls `execute`, it emits [`AgentEvent::HostToolCall`] and
    /// awaits the host's answer for `ms` milliseconds (the shim's
    /// effective timeout — the 120 s default when the spec carries none),
    /// then resolves to an error result so the turn continues. One method
    /// answers both questions (is it a host tool + how long to wait) to
    /// keep the dispatch branch a single lookup.
    fn host_tool_timeout_ms(&self) -> Option<u64> {
        None
    }

    /// Execute the tool with parsed arguments.
    async fn execute(&self, args: Value) -> ToolResult;

    /// Execute with a live partial-output sink.
    ///
    /// Default: ignore the sink and run [`Tool::execute`] — most tools produce
    /// nothing worth streaming. Only a tool that owns a long-running child
    /// process (currently `shell`) overrides this; the dispatch layer builds
    /// one sink per call out of the agent's event channel and the tool-call id,
    /// so concurrent calls route to their own cards.
    ///
    /// The returned [`ToolResult`] must be IDENTICAL to the one [`Tool::execute`]
    /// would have produced for the same arguments: streaming is a view, never a
    /// second source of truth.
    async fn execute_streaming(&self, args: Value, sink: OutputSink) -> ToolResult {
        let _ = sink;
        self.execute(args).await
    }
}

/// Which tools the LLM is allowed to see this turn, derived from workflow state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolFilter {
    /// Planning: read agent tools + `create_plan` + all memory tools.
    Planning,
    /// Executing: all agent tools + `complete_step`/`create_plan`/`update_plan`/
    /// `abandon_plan` + all memory tools. `skill_create` (authoring a skill
    /// file) is Executing-only in the base states — under a skill it needs an
    /// explicit allow-list entry; `skill_reload` is available in every state.
    Executing,
    /// Reviewing: all agent tools (so the closing sequence — spawn_agent,
    /// git, file_edit, file_append, shell — can run) + `finish`/`ask_user`/
    /// `current_plan`/`abandon_plan` + all memory tools. The plan is done, so
    /// `complete_step`/`create_plan`/`update_plan` are NOT available.
    /// `abandon_plan` is the escape hatch: an un-completable review pops the
    /// finished plan and returns to Planning, so the agent is never stuck.
    /// `write_review_report` is NEVER visible here: the main agent can never
    /// author a review — reports are authored only by spawned reviewers.
    Reviewing,
    /// Executing a `kind: "research"` plan — [`Executing`](Self::Executing)
    /// minus the source-mutating file tools.
    ///
    /// DISPATCH-ONLY since 2027-01-11: the workflow's `schema_filter` no longer
    /// advertises this surface for research plans — a per-kind advertised
    /// array rewrote the head on every plan-KIND change and collapsed the
    /// provider's prefix cache to 6,016 tokens with 15.7–17.9s TTFT
    /// (`.coding/analysis/cache-hit-6-report.md`, cause 2). The restriction
    /// itself is unchanged and still enforced here, at the gate.
    ///
    /// A research plan is *defined* as work that produces no source-code
    /// changes (it is the kind that skips review on completion). Denying
    /// `file_edit`/`file_write`/`file_append`/`convert_line_endings` turns
    /// that from a rule the prompt merely asserts into one the tool gate
    /// enforces.
    ///
    /// The ban is PATH-SCOPED, and this filter carries only the name half of
    /// it: a research plan may still write its own ARTIFACTS under
    /// `.coding/**` (analysis notes, extractor scripts, run logs — the
    /// deliverables of an investigation), which the dispatch layer passes
    /// through via `research_write_verdict`, because only dispatch sees
    /// the call's `path` argument. Source, docs, config, the protected
    /// side-car entries and `..` escapes stay denied there.
    ///
    /// NOT a security boundary: `shell` stays visible because investigation
    /// genuinely needs it, and a determined `shell` call can still write a
    /// file. The point is to stop the *accidental* drift where a plan marked
    /// research quietly starts editing code.
    ExecutingResearch,
    /// Plan-frozen executing surface — the ADVERTISEMENT filter for an active
    /// plan: [`Executing`](Self::Executing) plus `finish`.
    ///
    /// Why it exists: the provider prefix cache reuses the request body only
    /// up to the first changed byte, and the tools array rides at the head of
    /// that body — so the array changing at the Executing→Reviewing
    /// transition (`finish` joins, `complete_step`/`create_plan` leave)
    /// resets the cached prefix and re-bills the entire conversation
    /// (~40-75s of server-side prefill at late-plan context sizes; perf
    /// review L4, 2026-09-09). While a plan is active the schema array is
    /// therefore built from THIS filter — one byte-stable surface for the
    /// plan's whole lifetime (see `Workflow::schema_filter`).
    ///
    /// ADVERTISEMENT ONLY, NOT ENFORCEMENT: dispatch re-checks the per-state
    /// filter (`allowed_tools()`), so `complete_step`/`create_plan` being
    /// advertised during Reviewing and `finish` being advertised during
    /// Executing are rejected at dispatch with the state named in the error.
    /// The state discipline (no step/new-plan work mid-review, no finishing
    /// mid-execution) is unchanged — only the schema bytes are frozen.
    /// `skill_create` rides along for the same reason: it is Executing-only in
    /// practice, but the surface DURING Executing is this filter.
    ///
    /// Since 2027-01-11 this is the advertised surface for EVERY active plan,
    /// research plans included: a per-kind array changed the request head on
    /// every plan-kind change and collapsed the provider's prefix cache to
    /// 6,016 tokens with 15.7–17.9s TTFT (`.coding/analysis/cache-hit-6-report.md`,
    /// cause 2). A research plan's write restriction is enforced at dispatch by
    /// [`ToolFilter::ExecutingResearch`], never by this advertisement.
    PlanFrozen,
    /// Complete: read agent tools + `create_plan` + all memory tools.
    Complete,
    /// The FREE agent's dispatch gate (3a.5, row 11's engine form):
    /// everything the registration offered — no workflow state ever
    /// gates a free agent.
    /// [`NoPolicy`](crate::agent::policy::NoPolicy) answers with this
    /// gate; the free default registration offers all groups but Host,
    /// so the pair is the free surface. The hard rules above the arm
    /// (`write_review_report` reviewer-only) still apply.
    Free,
    /// A skill is active — only the named tools in the allow-list are visible
    /// (plus all memory tools, which are always available). Seeded from the
    /// active skill's `tools` field at `start_skill` time. The always-available
    /// set (`skill_reload`, ask_user, current_plan, the backlog tools, and the
    /// skill's exits `skill_end`/`abandon_skill` — a skill file that forgets
    /// to list them must never trap the agent) is visible regardless of the
    /// list. The full READ-ONLY surface rides it too (backlog 834ec126): every
    /// `ToolCategory::Agent` + `SafetyLevel::AutoRun` tool is auto-granted —
    /// AutoRun is the codebase's read-only contract, and a hand-maintained read
    /// list is exactly what drifted (it silently denied `read_files` inside
    /// merge_to_main). TRUSTED `mcp__` tools are excluded by name: they are
    /// AutoRun for APPROVAL only, and per-server trust never widens a skill's
    /// surface (the base-state arms exclude them the same way). `skill_create`
    /// is NOT always available — it needs an
    /// explicit allow-list entry (the create_skill overlay); when the file
    /// names it, the entry IS the grant.
    Skill(Vec<String>),
    /// A read-only reviewer sub-agent — a STRICT allow-list: only the named
    /// tools (+ `current_plan`, a read-only orientation query on the shared
    /// plan) are visible. Unlike [`ToolFilter::Skill`], NOTHING is
    /// auto-granted: memory tools (even reads) appear only when listed, and
    /// `ask_user` / backlog tools / plan-mutation tools / `finish` can never
    /// appear because the reviewer base list never names them. Seeded from
    /// the `role: "reviewer"` spawn path in `spawn_agent_shared`.
    ///
    /// This variant is the ONLY filter under which `write_review_report` is
    /// visible at all — the tool is constructor-only, granted exclusively on
    /// the `role: "reviewer"` spawn path. Every base state and every Skill
    /// allow-list denies it, so a review report can only ever be authored by
    /// a spawned reviewer, never by the main agent.
    Reviewer(Vec<String>),
}

impl ToolFilter {

    /// Whether this filter is an explicit allow-list that NAMES `name`.
    ///
    /// Only the constructor-granted variants ([`Skill`](Self::Skill),
    /// [`Reviewer`](Self::Reviewer)) can name a tool; the workflow states
    /// admit tools by category, never by an explicit roster. Used to let an
    /// explicit grant bypass progressive disclosure.
    pub fn explicitly_names(&self, name: &str) -> bool {
        match self {
            ToolFilter::Skill(list) | ToolFilter::Reviewer(list) => list.iter().any(|t| t == name),
            _ => false,
        }
    }

    /// Whether a tool of this category + safety + name is visible under this filter.
    pub fn allows(&self, category: ToolCategory, safety: SafetyLevel, name: &str) -> bool {
        // HARD RULE: a review report can only be authored by a spawned
        // reviewer — `write_review_report` is visible ONLY under the
        // constructor-granted [`ToolFilter::Reviewer`] allow-list (and only
        // when the list actually names it, enforced by the Reviewer arm
        // below). Every base state (Planning/Executing/Reviewing/Complete)
        // and every Skill allow-list denies it, so the main agent can never
        // author a code review — through the schema, at dispatch, or via a
        // skill that tries to list it. This is the tool-layer enforcement of
        // the reviewer-only authorship rule.
        if name == "write_review_report" && !matches!(self, ToolFilter::Reviewer(_)) {
            return false;
        }
        // 3a.5 (row 11's engine form): the FREE gate — everything the
        // registration offered, regardless of workflow state. Placed
        // after the hard rules above so they still bind.
        if matches!(self, ToolFilter::Free) {
            return true;
        }
        // `skill_create` (authoring a skill file) is EXECUTING-ONLY in the base
        // states: the arms below allow it in Executing / ExecutingResearch /
        // PlanFrozen, and Planning/Reviewing/Complete deny it. Under a SKILL it
        // requires an EXPLICIT allow-list entry (the create_skill overlay,
        // backlog 1b4dfad3): a reviewed, file-based grant — the same shape as
        // merge_to_main's `git`/`file_edit` entries, which grant landing writes
        // from Complete. Making it always-available (the skill_reload shape)
        // was rejected as the grant path: it would re-open an implicit
        // authoring back door in every state (the rule the user set in 2026,
        // memory 296b3c9c). The subagent surface (Reviewer) never gets it —
        // query, never mutate. Same shape as the reviewer-only rule above,
        // narrowed to that surface.
        if name == "skill_create" && matches!(self, ToolFilter::Reviewer(_)) {
            return false;
        }
        match self {
            // 3a.5: the free gate — everything the registration offered
            // (normally unreachable: the early return above handles Free;
            // this arm keeps the match exhaustive).
            ToolFilter::Free => true,
            ToolFilter::Planning => match category {
                // HARD RULE: no changes without a plan. Only read (AutoRun)
                // tools are visible — every mutation (file_edit/write/append,
                // shell, git) is hidden until a plan exists. Hiding (not just
                // approval-gating) makes the rule unskippable: the agent cannot
                // mutate the project in the Planning state. EXCEPTION:
                // spawn_agent is visible (it's NeedsApproval, so each spawn
                // still prompts) — the agent may fan out read-only/review
                // subagents from any state, including before a plan exists.
                // A TRUSTED MCP tool is AutoRun for APPROVAL only — its name
                // stays excluded here so per-server trust never widens the
                // plan-first gates (review: trust ≠ state visibility).
                ToolCategory::Agent => {
                    (safety == SafetyLevel::AutoRun && !name.starts_with("mcp__"))
                        || name == "spawn_agent"
                        // The `image_*` family is read-only w.r.t. the project
                        // (it reads an image inside the sandbox and calls the
                        // vision model), so the plan-first rule — no changes
                        // without a plan — does not justify hiding it: a plan
                        // built around an attached screenshot or design mockup
                        // must be able to look at the image before the plan
                        // exists. It stays NeedsApproval, so every call still
                        // prompts — the same reasoning as the Browser arm.
                        || name.starts_with("image_")
                }
                // create_plan is the planning tool (AutoRun — it writes only to
                // the sandboxed `.coding/plans/` dir); complete_step is NOT
                // available (no plan exists yet to complete steps against).
                // ask_user + current_plan are always available (asking isn't a
                // mutation; current_plan is a read).
                ToolCategory::Workflow => {
                    name == "create_plan"
                        || name == "skill_start"
                        // skill_reload re-reads the project's own skills dir
                        // into the live library — a read plus an in-memory
                        // swap, never a plan/workflow mutation — so it is
                        // available in EVERY state (and inside skills: see the
                        // Skill arm's always-available set).
                        || name == "skill_reload"
                        || name == "ask_user"
                        || name == "current_plan"
                        // backlog_add queues a benign, AutoRun, user-visible
                        // planning note — capturing a follow-up is exactly a
                        // Planning-state activity. backlog_status is always
                        // available like ask_user/current_plan: the backlog is
                        // user-owned state the agent may legitimately update
                        // from any state. backlog_list is a read-only query,
                        // always available too.
                        || name == "backlog_add"
                        || name == "backlog_status"
                        || name == "backlog_list"
                }
                ToolCategory::Memory => true, // always available
                // Browser tools are available in every state: they drive the
                // user-visible Browser tab (child WebView2 via CDP) or
                // headless pages, never project files, so the "no changes
                // without a plan" rule does not apply. Mutating ones
                // (navigate/close/eval/click/type) are NeedsApproval and
                // prompt the user on every call — the approval gate is the
                // guard.
                ToolCategory::Browser => true,
            },
            ToolFilter::Executing => match category {
                // A plan exists — all tools are available so the agent can
                // execute it. Write tools still go through the approval gate
                // (the user's safety mode), which is the correct guard here.
                ToolCategory::Agent => true,
                // All workflow tools are available. complete_step checks off the
                // current plan; create_plan pushes a sub-plan (nested work) or a
                // fresh plan; update_plan edits the active plan in place
                // (preserving completed steps); abandon_plan (auto-run,
                // last resort) pops a stale/wrong plan and resumes the parent;
                // skill_start/skill_end/abandon_skill drive the skill lifecycle
                // (available in Complete + Planning, NOT Executing — see below).
                // ask_user + current_plan are always available.
                ToolCategory::Workflow => {
                    name == "complete_step"
                        || name == "create_plan"
                        || name == "update_plan"
                        || name == "abandon_plan"
                        // skill_reload: every state (see the Planning arm).
                        // skill_create: EXECUTING ONLY — authoring a skill file
                        // is executing work. It is in PlanFrozen too, because
                        // that is the advertised surface while a plan is
                        // active; a call during Reviewing is rejected at
                        // dispatch with the state named.
                        || name == "skill_reload"
                        || name == "skill_create"
                        || name == "ask_user"
                        || name == "current_plan"
                        // backlog_add stays available mid-execution: the user
                        // often asks to queue a follow-up while work is in
                        // flight. backlog_status is always available (see the
                        // Planning arm's note); backlog_list is a read-only
                        // query, always available.
                        || name == "backlog_add"
                        || name == "backlog_status"
                        || name == "backlog_list"
                }
                ToolCategory::Memory => true,
                // A plan exists — all browser tools (reads + mutations) are
                // available; mutations still go through the approval gate.
                ToolCategory::Browser => true,
            },
            ToolFilter::ExecutingResearch => match category {
                // Same surface as Executing, minus the tools whose only
                // purpose is changing source files. `shell`, `git`, `search`
                // and the read tools stay — research needs to run and inspect
                // things, it just must not edit them. MCP tools are excluded
                // wholesale: a research plan is defined by producing no
                // source-code changes, and foreign MCP tools can mutate
                // anything (they stay NeedsApproval-gated in the states that
                // do allow them).
                //
                // DENIED BY NAME ONLY: this arm cannot see the call's target
                // path, so the `.coding/**` artifact carve-out for a research
                // plan is applied one layer down, in dispatch
                // (`research_write_verdict` + `Sandbox::is_artifact_write_target`).
                ToolCategory::Agent => {
                    !matches!(
                        name,
                        "file_edit" | "file_write" | "file_append" | "convert_line_endings"
                            | "multi_edit"
                    ) && !name.starts_with("mcp__")
                }
                // Same surface as Executing, skill_create included: a skill
                // file is a `.coding/**` artifact, not source — a research
                // plan's restriction is about source-code changes.
                ToolCategory::Workflow => {
                    name == "complete_step"
                        || name == "create_plan"
                        || name == "update_plan"
                        || name == "abandon_plan"
                        || name == "skill_reload"
                        || name == "skill_create"
                        || name == "ask_user"
                        || name == "current_plan"
                        || name == "backlog_add"
                        || name == "backlog_status"
                        || name == "backlog_list"
                }
                ToolCategory::Memory => true,
                // Investigating a running web app is squarely research work.
                ToolCategory::Browser => true,
            },
            ToolFilter::PlanFrozen => match category {
                // The plan-frozen advertisement: identical to Executing on
                // every category except Workflow, which adds `finish` so the
                // Executing→Reviewing transition changes no schema bytes.
                ToolCategory::Agent => true,
                // Executing's workflow surface plus `finish` (the Reviewing
                // exit). During Executing a finish call is rejected at
                // dispatch (the per-state filter has no finish); during
                // Reviewing complete_step/create_plan calls are rejected the
                // same way. The array is an advertisement; the per-state
                // filter re-checked at dispatch is the gate.
                ToolCategory::Workflow => {
                    name == "complete_step"
                        || name == "create_plan"
                        || name == "update_plan"
                        || name == "abandon_plan"
                        // Carried here because PlanFrozen IS the advertised
                        // surface during Executing; the per-state arms above
                        // decide whether a call actually runs (skill_create is
                        // Executing-only, skill_reload is in every state).
                        || name == "skill_reload"
                        || name == "skill_create"
                        || name == "finish"
                        || name == "ask_user"
                        || name == "current_plan"
                        || name == "backlog_add"
                        || name == "backlog_status"
                        || name == "backlog_list"
                }
                ToolCategory::Memory => true,
                ToolCategory::Browser => true,
            },
            ToolFilter::Reviewing => match category {
                // The plan is done — the review→fix→commit closing sequence is
                // in flight. ALL agent tools are available so the agent can
                // spawn a reviewer subagent, read its report, fix findings
                // (file_edit/shell), and commit (git). Write tools still go
                // through the approval gate (the user's safety mode).
                ToolCategory::Agent => true,
                // Browser tools are available during the closing sequence too
                // (~800 tokens/turn, mitigated by progressive disclosure):
                // verifying a frontend fix live (navigate → screenshot the
                // visible tab) is review-adjacent work, the tools never
                // mutate project files, and mutating ones still prompt via
                // their NeedsApproval gate. A reviewer subagent gets the tools
                // through its own allow-list.
                ToolCategory::Browser => true,
                // `finish` is the ONLY way out of Reviewing → Complete (and it
                // is gated on a review report). `abandon_plan` is the escape
                // hatch: an un-completable review (reviewer keeps failing, the
                // user declines to retry) pops the finished plan and returns
                // to Planning — the main agent is never stuck in Reviewing.
                // ask_user + current_plan are always available.
                // complete_step/create_plan are NOT: the plan is finished, so
                // no step or new-plan work is allowed mid-review. update_plan
                // IS available — fully callable for the main agent (title/
                // goal/context/steps append included; the workflow method
                // accepts them in Reviewing like Executing, minus
                // complete_step). Backlog 24e1c98e: fixing review findings or
                // appending follow-on fix work mid-closing-sequence is
                // legitimate; the regression_test field stays accepted (the
                // finish↔update_plan deadlock fix). The reviewer subagent
                // never sees this tool: ToolFilter::Reviewer's strict
                // allow-list never names plan-mutation tools, and every
                // subagent also runs with plan_mutations_allowed(false).
                ToolCategory::Workflow => {
                    name == "finish"
                        || name == "abandon_plan"
                        // skill_reload: every state, the closing sequence
                        // included — swapping the registry touches no plan
                        // state. (skill_create is denied here.)
                        || name == "skill_reload"
                        || name == "ask_user"
                        || name == "current_plan"
                        || name == "update_plan"
                        // The backlog tools are user-facing queue operations,
                        // not plan mutations — a direct user request to queue
                        // an item or update a status must never be impossible
                        // mid-closing-sequence (2026-12-30 reversal of the
                        // 2026-09-04 decision, after two blocked user requests
                        // and one silently-lost add). backlog_list is a
                        // read-only query. The reviewer subagent still never
                        // sees these (ToolFilter::Reviewer's allow-list
                        // excludes them).
                        || name == "backlog_add"
                        || name == "backlog_status"
                        || name == "backlog_list"
                }
                ToolCategory::Memory => true,
            },
            ToolFilter::Complete => match category {
                // HARD RULE: no changes without a plan, even after the previous
                // plan completed. Only read tools + create_plan are visible —
                // to make a follow-up change, the agent must plan first.
                // EXCEPTION: spawn_agent is visible (it's NeedsApproval, so
                // each spawn still prompts) — the agent may fan out
                // read-only/review subagents from Complete too.
                // A TRUSTED MCP tool is AutoRun for APPROVAL only — its name
                // stays excluded here so per-server trust never widens the
                // plan-first gates (review: trust ≠ state visibility).
                ToolCategory::Agent => {
                    (safety == SafetyLevel::AutoRun && !name.starts_with("mcp__"))
                        || name == "spawn_agent"
                        // The `image_*` family is read-only w.r.t. the project
                        // (it reads an image inside the sandbox and calls the
                        // vision model), so the plan-first rule — no changes
                        // without a plan — does not justify hiding it: a plan
                        // built around an attached screenshot or design mockup
                        // must be able to look at the image before the plan
                        // exists. It stays NeedsApproval, so every call still
                        // prompts — the same reasoning as the Browser arm.
                        || name.starts_with("image_")
                }
                // Browser tools (reads AND mutations) stay visible in Complete:
                // between tasks is exactly when the user asks the agent to
                // open/navigate a page for them to follow. They drive the
                // user-visible Browser tab or headless pages — never project
                // files — and mutating ones prompt the user on every call
                // (NeedsApproval), so the approval gate is the guard.
                ToolCategory::Browser => true,
                // Allow create_plan so the agent can start a new plan (a
                // follow-up task or bug fix). complete_step is NOT available
                // (the previous plan is already done). skill_start IS available
                // — a finished plan is exactly when the user may want to run a
                // skill (e.g. merge_to_main). skill_end/abandon_skill are only
                // meaningful while a skill is active (the Skill filter always
                // exposes them), so they're hidden here.
                // ask_user + current_plan are always available.
                ToolCategory::Workflow => {
                    name == "create_plan"
                        || name == "skill_start"
                        // skill_reload: every state (see the Planning arm) —
                        // between tasks is exactly when a skill file may have
                        // been hand-edited.
                        || name == "skill_reload"
                        || name == "ask_user"
                        || name == "current_plan"
                        // backlog_add stays available in Complete — capturing
                        // a user follow-up as a note needs no new plan.
                        // backlog_status is always available; backlog_list is
                        // a read-only query.
                        || name == "backlog_add"
                        || name == "backlog_status"
                        || name == "backlog_list"
                }
                ToolCategory::Memory => true,
            },
            ToolFilter::Skill(allowed) => match category {
                // Only the tools named in the skill's allow-list are visible,
                // EXCEPT for the always-available sets below.
                // Memory tools + ask_user + current_plan + the backlog tools
                // are always available regardless of the list (asking a
                // question, reading the active plan, or touching the user's
                // queue are never mutations of the plan/workflow, and a skill
                // may need any of them — the user asked for backlog_status
                // in all states). backlog_add rides the set too (backlog
                // 66c65db9): the 2026-12-30 reversal's principle — a direct
                // user request to queue an item must never be impossible —
                // extends mid-skill, e.g. a run-all item invoking
                // merge_to_main when the user steers to queue an item.
                // load_tools rides it too (backlog 77efc1b7) — see its
                // comment below.
                ToolCategory::Memory => true,
                // The FULL read-only surface is always available inside a skill
                // (backlog 834ec126). Pre-fix every read needed an allow-list
                // entry, and the hand-maintained lists silently missed the live
                // names — `read_files` was REJECTED inside merge_to_main,
                // forcing a Get-Content shell workaround while reading
                // `.coding/knowledge/**` (the incident this grant closes).
                // Wholesale by category+safety on purpose: a name list is
                // exactly what drifted; this is the read surface a
                // `role: "reviewer"` sub-agent gets. Every mutating tool is
                // NeedsApproval, so an Agent+AutoRun tool reads and nothing
                // else — EXCEPT a TRUSTED MCP tool, which is AutoRun for
                // APPROVAL only; its name stays excluded here exactly as in
                // the Planning/Complete arms, so per-server trust never widens
                // a skill's surface (review: trust ≠ state visibility).
                // `write_review_report` is Agent+AutoRun too, but the guard at
                // the top of `allows` keeps it reviewer-only. The write side is
                // untouched: shell/git/file_edit/file_write/multi_edit/
                // file_append/convert_line_endings/spawn_agent are
                // NeedsApproval and still require their allow-list entry.
                ToolCategory::Agent
                    if safety == SafetyLevel::AutoRun && !name.starts_with("mcp__") =>
                {
                    true
                }
                _ => {
                    name == "ask_user"
                        || name == "current_plan"
                        // skill_reload rides the always-available set: a reload
                        // is a read + in-memory swap, and mid-skill is exactly
                        // when a hand-edited skill file may need picking up
                        // (e.g. a run-all item in merge_to_main). skill_create
                        // deliberately does NOT — it stays Executing-only in the
                        // base states and is reachable here only by an explicit
                        // allow-list entry (the create_skill overlay; the guard
                        // at the top of `allows` still denies the Reviewer
                        // surface). The entry below is that grant path, and it
                        // is deliberate: a skill file in the repo is reviewed.
                        || name == "skill_reload"
                        // The skill's exits are ALWAYS available — a skill
                        // file that forgets to list them must never trap the
                        // agent mid-skill (the same never-stuck rule the
                        // Reviewing arm documents for abandon_plan). skill_end
                        // lands in target_state; abandon_skill rolls back.
                        || name == "skill_end"
                        || name == "abandon_skill"
                        || name == "backlog_add"
                        || name == "backlog_status"
                        || name == "backlog_list"
                        // load_tools rides the always-available set (backlog
                        // 77efc1b7): a skill whose allow-list names MCP
                        // tools needs the loader to materialize them — they
                        // don't exist in the registry until the group is
                        // revealed (named browser/image tools already
                        // bypass deferral via `explicitly_names`). The
                        // loaded tools still pass through this allow-list,
                        // so this widens nothing.
                        || name == "load_tools"
                        || allowed.iter().any(|n| n == name)
                }
            },
            ToolFilter::Reviewer(allowed) => {
                // A read-only reviewer sub-agent: a STRICT allow-list — only
                // the named tools + current_plan (read-only orientation on
                // the shared plan) are visible. Unlike Skill, NOTHING is
                // auto-granted: memory tools (even reads) appear only when
                // listed, and ask_user / backlog tools / plan-mutation tools
                // / finish can never appear because the reviewer base list
                // never names them. This is the enforcement point of the
                // reviewer contract: query, never mutate.
                name == "current_plan" || allowed.iter().any(|n| n == name)
            }
        }
    }
}

/// The registry of all available tools.
/// The progressive-disclosure groups a registry can reveal, and the one-line
/// index the model sees for the ones still hidden.
///
/// Kept here (not in the prompt module) so the index can never drift from the
/// tools that actually exist: it is generated from the live registry.
pub const DEFERRED_GROUPS: &[(&str, &str)] = &[
    (
        "browser",
        "drive a headless browser: navigate, click, type, eval JS, screenshot, DOM snapshot, console logs, multi-page control",
    ),
    (
        "image",
        "read an image with the vision model: diagnose an error screenshot, extract text, turn a UI mockup into code, explain a diagram or chart, diff two UI screenshots",
    ),
];

/// The deferred-group table for THIS install: the static base (browser,
/// image) plus one `mcp.<server>` group per ENABLED configured MCP server
/// (see [`crate::config::mcp`]). Built by the agent factory at
/// registry-construction time from the parsed `mcp.toml` — an absent or
/// empty config yields exactly the static base, so prompts stay
/// byte-identical on installs that configure no MCP servers.
pub fn deferred_groups_with(mcp: &[crate::config::mcp::McpServerDef]) -> Vec<(String, String)> {
    let mut groups: Vec<(String, String)> = DEFERRED_GROUPS
        .iter()
        .map(|(g, s)| ((*g).to_string(), (*s).to_string()))
        .collect();
    for server in mcp.iter().filter(|s| s.enabled) {
        groups.push((
            format!("mcp.{}", server.name),
            format!(
                "tools from the '{}' MCP server — load the group, then call them by name \
                 (each call goes through your approval gate)",
                server.name
            ),
        ));
    }
    groups
}

/// Shared, interior-mutable store for tools that JOIN the registry after
/// it was built — today only MCP tools, materialized when a `load_tools`
/// reveal connects to a server and lists what it offers.
///
/// The classic registry pattern ([`LoadedGroups`]) breaks the
/// load_tools-lives-inside-the-registry cycle with a shared set; this is
/// the same move for the tools themselves. The registry keeps a clone and
/// consults the slot in `get`/`iter`/`schemas`/`dispatch`, so a revealed
/// tool is callable and advertised from the next request on — without
/// wrapping the whole registry in an `Arc` or changing `register`'s
/// receiver for the ~100 existing call sites.
#[derive(Clone, Default)]
pub struct ToolSlot(std::sync::Arc<std::sync::RwLock<Vec<std::sync::Arc<dyn Tool>>>>);

impl ToolSlot {
    /// A fresh, empty slot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a dynamically-revealed tool (insertion order preserved).
    /// Duplicate names are the caller's problem — the MCP reveal path
    /// checks [`Self::contains_name`] first.
    pub fn push(&self, tool: std::sync::Arc<dyn Tool>) {
        self.0.write().expect("tool slot lock poisoned").push(tool);
    }

    /// Whether a tool with this name is already in the slot (reveal-side
    /// dedup guard).
    pub fn contains_name(&self, name: &str) -> bool {
        self.0
            .read()
            .expect("tool slot lock poisoned")
            .iter()
            .any(|t| t.name() == name)
    }

    /// A snapshot of the slot's tools (Arc clones — cheap).
    fn snapshot(&self) -> Vec<std::sync::Arc<dyn Tool>> {
        self.0.read().expect("tool slot lock poisoned").clone()
    }
}

/// The set of progressive-disclosure groups revealed so far, shared between a
/// [`ToolRegistry`] and the `load_tools` tool that reveals them.
///
/// Interior mutability is required, not incidental: an agent holds its
/// registry behind an `Arc`, and `load_tools` is itself a tool *inside* that
/// registry. A shared handle breaks the cycle — both sides hold a clone of
/// the same set, so a reveal is visible to the next `schemas()` call without
/// anyone needing `&mut ToolRegistry`.
#[derive(Clone, Default)]
pub struct LoadedGroups(std::sync::Arc<std::sync::RwLock<std::collections::HashSet<String>>>);

impl LoadedGroups {
    /// A fresh, empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `group` has been revealed.
    pub fn contains(&self, group: &str) -> bool {
        self.0
            .read()
            .expect("loaded groups lock poisoned")
            .contains(group)
    }

    /// Reveal `group`; returns `false` if it was already revealed.
    pub fn insert(&self, group: &str) -> bool {
        self.0
            .write()
            .expect("loaded groups lock poisoned")
            .insert(group.to_string())
    }
}

impl std::fmt::Debug for LoadedGroups {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = self.0.read().expect("loaded groups lock poisoned");
        f.debug_set().entries(set.iter()).finish()
    }
}

pub struct ToolRegistry {
    tools: HashMap<String, std::sync::Arc<dyn Tool>>,
    /// Dynamically revealed tools (MCP) — join via the shared slot when
    /// `load_tools` connects to a server and lists its tools.
    dynamic: ToolSlot,
    /// The deferred-group table this registry advertises: the static base
    /// plus any configured `mcp.<server>` groups (see
    /// [`deferred_groups_with`]).
    groups: Vec<(String, String)>,
    /// Deferred groups the agent has asked for with `load_tools`. Tools in a
    /// group stay out of the `tools` array until their group is in here.
    loaded_groups: LoadedGroups,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::with_groups(LoadedGroups::new(), deferred_groups_with(&[]))
    }

    /// Build a registry sharing an existing reveal-set, so the `load_tools`
    /// tool registered inside it can reveal groups this registry advertises.
    /// Uses the static deferred-group table (no MCP servers).
    pub fn with_loaded_groups(groups: LoadedGroups) -> Self {
        Self::with_groups(groups, deferred_groups_with(&[]))
    }

    /// Build with an explicit deferred-group table (static base + MCP
    /// groups via [`deferred_groups_with`]) and a fresh dynamic-tool slot.
    pub fn with_groups(groups: LoadedGroups, table: Vec<(String, String)>) -> Self {
        Self {
            tools: HashMap::new(),
            dynamic: ToolSlot::new(),
            groups: table,
            loaded_groups: groups,
        }
    }

    /// The dynamic-tool slot, to hand to the MCP reveal path BEFORE the
    /// `load_tools` tool is registered (same shared-handle pattern as
    /// [`Self::loaded_groups`]).
    pub fn dynamic_slot(&self) -> ToolSlot {
        self.dynamic.clone()
    }

    /// The shared reveal-set (to hand to the `load_tools` tool).
    pub fn loaded_groups(&self) -> LoadedGroups {
        self.loaded_groups.clone()
    }

    /// Reveal a deferred group, so its tools join the `tools` array from the
    /// next request on. Returns the names revealed (empty if the group is
    /// unknown or was already loaded).
    pub fn load_group(&self, group: &str) -> Vec<String> {
        if !self.groups.iter().any(|(g, _)| g == group) {
            return Vec::new();
        }
        if !self.loaded_groups.insert(group) {
            return Vec::new();
        }
        let mut names: Vec<String> = self
            .iter()
            .filter(|t| t.deferred_group() == Some(group) && t.available())
            .map(|t| t.name().to_string())
            .collect();
        names.sort();
        names
    }

    /// Whether a deferred group has been revealed.
    pub fn group_loaded(&self, group: &str) -> bool {
        self.loaded_groups.contains(group)
    }

    /// The groups still hidden **and loadable under `filter`**, with their
    /// one-line descriptions — the index rendered into the stable head.
    ///
    /// Filter-aware on purpose. A group is only worth advertising if loading
    /// it would actually produce tools this agent can use: a category the
    /// filter disallows in the current state would cost index tokens (and a
    /// `load_tools` schema) to sell something that cannot be delivered.
    /// Groups whose tools are all unavailable — no vision model, CDP off —
    /// drop out for the same reason. (The browser family is loadable in
    /// Reviewing — the closing sequence allows it for live frontend
    /// verification — so it is advertised there like anywhere else.)
    pub fn hidden_groups_for(&self, filter: &ToolFilter) -> Vec<(String, String)> {
        let tools: Vec<_> = self.iter().collect();
        self.groups
            .iter()
            .filter(|(g, _)| !self.loaded_groups.contains(g))
            .filter(|(g, _)| {
                // MCP groups have NO registered tools until the reveal
                // connects and lists them — probe the filter with a
                // synthetic tool instead (category Agent, NeedsApproval,
                // mcp__ name so the research arm's prefix rule applies).
                if g.starts_with("mcp.") {
                    return filter.allows(
                        ToolCategory::Agent,
                        SafetyLevel::NeedsApproval,
                        "mcp__probe__probe",
                    );
                }
                tools.iter().any(|t| {
                    t.deferred_group() == Some(g.as_str())
                        && t.available()
                        && filter.allows(t.category(), t.safety(), t.name())
                })
            })
            .cloned()
            .collect()
    }

    /// Register a tool.
    pub fn register(&mut self, tool: Box<dyn Tool>) {
        self.tools
            .insert(tool.name().to_string(), std::sync::Arc::from(tool));
    }

    /// Remove a registered tool by name (2c.2/G2: the `ToolSelection`
    /// exclude = a per-name carve-out — the tool array never advertises
    /// tools the caller excluded). Not for dynamically revealed MCP tools
    /// (they ride the shared slot, not this map). Returns whether it was
    /// present.
    pub fn unregister(&mut self, name: &str) -> bool {
        self.tools.remove(name).is_some()
    }

    /// Look up a tool by name (registered or dynamically revealed).
    /// Returns an owned `Arc` clone so callers can hold the tool across
    /// awaits without borrowing the registry.
    pub fn get(&self, name: &str) -> Option<std::sync::Arc<dyn Tool>> {
        if let Some(t) = self.tools.get(name) {
            return Some(std::sync::Arc::clone(t));
        }
        self.dynamic
            .snapshot()
            .into_iter()
            .find(|t| t.name() == name)
    }

    /// Iterate over all tools — registered first, then dynamically revealed
    /// (slot order). Snapshot semantics: an owned `IntoIter`, safe to hold
    /// across awaits.
    pub fn iter(&self) -> std::vec::IntoIter<std::sync::Arc<dyn Tool>> {
        let mut all: Vec<std::sync::Arc<dyn Tool>> = self.tools.values().cloned().collect();
        all.extend(self.dynamic.snapshot());
        all.into_iter()
    }

    /// Build the `tools` array for the LLM, filtered by the workflow gate.
    ///
    /// Each filter arm decides whether a tool is included — including Memory
    /// tools: most arms admit all of them, but a strict allow-list (e.g. a
    /// read-only reviewer) only includes the named ones, so a reviewer is
    /// never even *advertised* memory-mutation tools. Strict schema
    /// enforcement (`strict: true` + strict-legal normalization, plan
    /// 21118961) is applied ONLY to the mutation/plan tools
    /// ([`strict::STRICT_TOOLS`](crate::provider::strict::STRICT_TOOLS)) and
    /// only when `caps.supports_strict_schema` — this is the single decision
    /// point, so the advertised array, the token estimate, and the
    /// circuit-breaker's corrective schema all agree.
    pub fn schemas(&self, caps: &Capabilities, filter: &ToolFilter) -> Vec<ToolSchema> {
        let mut out = Vec::new();
        for tool in self.iter() {
            // A tool whose dependency is not configured (no vision model, CDP
            // inspection off) can only ever return "not configured" — leave it
            // out of the array rather than pay context for an error path.
            if !tool.available() {
                continue;
            }
            let category = tool.category();
            let safety = tool.safety();
            let name = tool.name();
            // Progressive disclosure: a grouped tool costs nothing until the
            // agent asks for its group (see `load_tools`).
            //
            // An EXPLICIT allow-list wins over deferral: when a skill or a
            // reviewer spawn names a tool outright, someone has already
            // decided that agent needs it, and making them spend a turn on
            // load_tools to get a tool they were handed would be absurd.
            if let Some(group) = tool.deferred_group() {
                if !self.loaded_groups.contains(group) && !filter.explicitly_names(name) {
                    continue;
                }
            }
            // The filter decides inclusion for every category (memory tools
            // are NOT unconditionally included — Reviewer must be able to
            // hide them from the schema).
            if !filter.allows(category, safety, name) {
                continue;
            }
            // `load_tools` only earns its ~700 chars when there is a group it
            // could usefully reveal — `hidden_groups_for` is filter-aware, so
            // when every hidden group's tools are unavailable under the
            // current filter (category-blocked, no vision model, CDP off),
            // the loader would be advertising a door that opens onto nothing.
            if name == "load_tools" && self.hidden_groups_for(filter).is_empty() {
                continue;
            }
            let mut schema = tool.schema();
            // Strict-mode schemas (plan 21118961): the mutation/plan
            // tools are normalized to strict-legal form and flagged
            // `strict: true` — but only on endpoints that support
            // strict. Everything else stays verbatim with no flag: an
            // un-normalized schema claiming strict is rejected by
            // providers that enforce it, and read-only tools buy
            // nothing from the constraint.
            crate::provider::strict::apply(&mut schema, caps.supports_strict_schema);
            out.push(schema);
        }
        // Deterministic ordering for provider prompt-cache prefix stability:
        // HashMap iteration order is in-process-stable but not guaranteed
        // across restarts, which can reshuffle the tools array and reset the
        // cache for no semantic reason. The cache law needs DETERMINISM, not
        // alphabetical order specifically — so the semantic/knowledge tools
        // the agent underuses (memory + code-graph + search) sort FIRST for
        // primacy at the tool-selection point (order effects are real for the
        // smaller/local models this app supports), with plain alphabetical
        // order within each class. See `priority_class`.
        out.sort_by_key(|s| (priority_class(&s.name), s.name.clone()));
        out
    }

    /// Dispatch a tool call. Returns an error result if the tool is unknown.
    pub async fn dispatch(&self, call: &ToolCall) -> ToolResult {
        self.dispatch_streaming(call, OutputSink::none()).await
    }

    /// Dispatch a tool call with a live partial-output sink.
    ///
    /// The sink is display-only ([`OutputSink`]): the returned result is
    /// identical to [`ToolRegistry::dispatch`]'s for the same call — streaming
    /// is a view of the call, never a second source of truth.
    pub async fn dispatch_streaming(&self, call: &ToolCall, sink: OutputSink) -> ToolResult {
        match self.get(&call.name) {
            // The tool is an owned Arc clone (the registry's get snapshots
            // its maps): `execute_streaming` takes `serde_json::Value` by value
            // and runs across awaits with no borrow of the registry.
            Some(tool) => tool.execute_streaming(call.arguments.clone(), sink).await,
            None => {
                // A retired name gets the one-shot redirect sentence
                // appended (backlog 6954f3e9) — the model recovers on the
                // next call instead of dead-ending on "unknown tool".
                let mut msg = format!(
                    "unknown tool '{}'. Available: {}",
                    call.name,
                    self.available_names()
                );
                if let Some(redirect) = error_message::legacy_tool_redirect(&call.name) {
                    msg.push_str(" — ");
                    msg.push_str(redirect);
                }
                ToolResult::error(msg)
            }
        }
    }

    /// A comma-separated list of available tool names (for error messages).
    fn available_names(&self) -> String {
        let mut names: Vec<String> = self.iter().map(|t| t.name().to_string()).collect();
        names.sort();
        names.join(", ")
    }
}

/// Priority class for the deterministic `tools` array order (see
/// [`ToolRegistry::schemas`]).
///
/// 3-tier ordering preserves provider prompt-cache prefix stability across
/// workflow state transitions (Planning -> Executing -> Reviewing):
/// - Class 0: Underused semantic/knowledge tools (memory + code graph + text search)
///   sort FIRST for primacy at the tool-selection point.
/// - Class 1: Universal base tools visible across all workflow states
///   (read_files, git_read, ask_user, backlog_*, etc.).
/// - Class 2: State-dependent workflow and mutation tools (file_edit, file_write,
///   shell, git, create_plan, complete_step, etc.).
///
/// Because state-dependent tools are segregated into Class 2, transitioning
/// from Planning to Executing or Reviewing only appends or mutates the tail of
/// the `tools` array, leaving the Class 0 + Class 1 prefix 100% byte-stable.
/// Alphabetical by name within each class (the sort key is `(class, name)`).
fn priority_class(name: &str) -> u8 {
    const SEMANTIC_FIRST: &[&str] = &[
        "graph_context",
        "graph_impact",
        "graph_path",
        "graph_search",
        "memory_consolidate",
        "memory_recall",
        "memory_write",
        "search",
        "search_read",
    ];
    const UNIVERSAL_BASE: &[&str] = &[
        "ask_user",
        "backlog_list",
        "convert_line_endings",
        "current_plan",
        "git_read",
        "list_models",
        "read_files",
        "web_fetch",
    ];
    if SEMANTIC_FIRST.contains(&name) {
        0
    } else if UNIVERSAL_BASE.contains(&name) {
        1
    } else {
        2
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Backlog c19ec2ff (c): a sequence-typed param delivered as one
    /// stringified JSON array is repaired at the dispatch seam; anything
    /// that doesn't parse as a clean array is left for the tool's own
    /// positional error.
    #[test]
    fn repair_stringified_sequences_splices_parsed_array() {
        // A clean stringified array is spliced in.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "files": {"type": "array", "items": {"type": "object"}}
            },
            "required": ["files"]
        });
        let mut args = serde_json::json!({
            "files": "[{\"path\": \"a.rs\"}, {\"path\": \"b.rs\"}]"
        });
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(
            args["files"],
            serde_json::json!([{"path": "a.rs"}, {"path": "b.rs"}])
        );

        // A string-typed param is untouched.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}}
        });
        let mut args = serde_json::json!({"path": "a.rs"});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["path"], serde_json::json!("a.rs"));

        // A string parsing to an OBJECT is left for the tool's error.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"files": {"type": "array"}}
        });
        let mut args = serde_json::json!({"files": "{\"path\": \"a.rs\"}"});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["files"], serde_json::json!("{\"path\": \"a.rs\"}"));

        // A malformed string stays a string (read_files' lenient layer).
        let mut args = serde_json::json!({"files": "[{\"path\": \"a.rs\""});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["files"], serde_json::json!("[{\"path\": \"a.rs\""));

        // Nested repair: an array-typed property inside array items
        // (the multi_edit files[].ops shape) is repaired too.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "files": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "ops": {"type": "array"}
                        }
                    }
                }
            }
        });
        let mut args = serde_json::json!({"files": [{"path": "a.rs", "ops": "[\"d2\"]"}]});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["files"][0]["ops"], serde_json::json!(["d2"]));
    }

    /// Review B11: the draft-04 tuple form of `items` (`"items": [s0, s1]`)
    /// is walked positionally by the null repair — each element with ITS
    /// schema — so an optional "null" inside a tuple element is dropped, a
    /// required one is kept, and an element beyond the tuple is untouched.
    #[test]
    fn tool_mod_sanitize_stringified_nulls_repairs_draft04_tuple_items() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "pair": {
                    "type": "array",
                    "items": [
                        {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "note": {"type": ["string", "null"]}
                            },
                            "required": ["path"]
                        },
                        {
                            "type": "object",
                            "properties": {"label": {"type": ["string", "null"]}}
                        }
                    ]
                }
            }
        });
        let mut args = serde_json::json!({
            "pair": [
                {"path": "a.rs", "note": "null"},
                {"label": "null"},
                {"label": "null"}
            ]
        });
        drop_stringified_nulls(&schema, &mut args);
        assert_eq!(args["pair"][0], serde_json::json!({"path": "a.rs"}));
        assert_eq!(args["pair"][1], serde_json::json!({}));
        // Beyond the tuple there is no positional schema: untouched.
        assert_eq!(args["pair"][2], serde_json::json!({"label": "null"}));
    }

    /// Review B11: the same positional tuple walk in the sequence repair — a
    /// stringified array inside a tuple element is spliced, and an element
    /// beyond the tuple keeps its string for the tool's own error.
    #[test]
    fn tool_mod_repair_stringified_sequences_repairs_draft04_tuple_items() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "pair": {
                    "type": "array",
                    "items": [
                        {"type": "object", "properties": {"files": {"type": "array"}}},
                        {
                            "type": "object",
                            "properties": {
                                "tags": {"type": "array", "items": {"type": "string"}}
                            }
                        }
                    ]
                }
            }
        });
        let mut args = serde_json::json!({
            "pair": [
                {"files": "[{\"path\": \"a.rs\"}]"},
                {"tags": "[\"x\", \"y\"]"},
                {"files": "[\"d2\"]"}
            ]
        });
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(
            args["pair"][0]["files"],
            serde_json::json!([{"path": "a.rs"}])
        );
        assert_eq!(args["pair"][1]["tags"], serde_json::json!(["x", "y"]));
        assert_eq!(args["pair"][2]["files"], serde_json::json!("[\"d2\"]"));
    }

    /// Regression (plan f89fd63d step 4, simFactories01[389]): a
    /// line-range parameter delivered as TEXT — `"108, 130"`, `"108-130"`,
    /// `"108..130"`, `"108:130"`, `"[108, 130]"` — becomes the integer
    /// pair the tool takes. Nothing else about the range is touched: the
    /// tool validates order and bounds.
    #[test]
    fn lines_text_range_is_coerced() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"lines": {"type": "array", "items": {"type": "integer"}}}
        });
        for text in ["108, 130", "108-130", "108..130", "108:130", "[108, 130]"] {
            let mut args = serde_json::json!({"lines": text});
            repair_stringified_sequences(&schema, &mut args);
            assert_eq!(args["lines"], serde_json::json!([108, 130]), "form: {text}");
        }
    }

    /// Only a text range of exactly two integers is coerced. A lone number,
    /// junk, a three-part list and a trailing dash stay strings — the
    /// argument-shape error names them with an example.
    #[test]
    fn non_range_string_left_alone() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"lines": {"type": "array", "items": {"type": "integer"}}}
        });
        for text in ["108", "abc", "1,2,3", "108-130-5", "1.5-3", ""] {
            let mut args = serde_json::json!({"lines": text});
            repair_stringified_sequences(&schema, &mut args);
            assert_eq!(args["lines"], serde_json::json!(text), "form: {text:?}");
        }
        // A sequence of strings is never range-coerced.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"tags": {"type": "array", "items": {"type": "string"}}}
        });
        let mut args = serde_json::json!({"tags": "a, b"});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["tags"], serde_json::json!("a, b"));
    }

    /// One object delivered where an array of objects belongs — as the bare
    /// object, or as a string that cleanly parses to one — becomes a
    /// one-element array. The pinned bare `{"type": "array"}` without
    /// `items` is untouched.
    #[test]
    fn single_object_is_wrapped_for_object_array() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "files": {"type": "array", "items": {"type": "object"}},
                "ops": {"type": "array", "items": {"anyOf": [
                    {"type": "string"},
                    {"type": "object"}
                ]}},
                "bare": {"type": "array"}
            }
        });
        let mut args = serde_json::json!({"files": {"path": "a.rs", "ops": ["d2"]}});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(
            args["files"],
            serde_json::json!([{"path": "a.rs", "ops": ["d2"]}])
        );

        let mut args = serde_json::json!({"ops": "{\"old_string\":\"a\",\"new_string\":\"b\"}"});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(
            args["ops"],
            serde_json::json!([{"old_string": "a", "new_string": "b"}])
        );

        let mut args = serde_json::json!({"bare": "{\"path\":\"a.rs\"}"});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["bare"], serde_json::json!("{\"path\":\"a.rs\"}"));
    }

    /// A payload quoted TWICE — the model stringified an already-stringified
    /// array — is unwrapped at the seam: two parse passes, never more. A
    /// payload quoted three times stays a string for the shape error.
    #[test]
    fn double_encoded_array_string_is_repaired() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"files": {"type": "array", "items": {"type": "object"}}}
        });
        // The delivered string is a JSON string LITERAL whose text is the
        // stringified array.
        let mut args = serde_json::json!({"files": "\"[{\\\"path\\\":\\\"a.rs\\\"}]\""});
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["files"], serde_json::json!([{"path": "a.rs"}]));

        // Quoted three times: the second pass is not a clean array either,
        // so nothing is spliced — the shape error names it.
        let mut args = serde_json::json!({"files": "\"\\\"[{\\\"path\\\":\\\"a.rs\\\"}]\\\"\""});
        let original = args["files"].clone();
        repair_stringified_sequences(&schema, &mut args);
        assert_eq!(args["files"], original);
    }

    /// Backlog c19ec2ff (c): the parse helper reports the 0-based byte
    /// position of a parse failure and names the JSON kind on a clean
    /// non-array parse — the positional input read_files' error needs.
    #[test]
    fn parse_stringified_sequence_reports_byte_position() {
        assert_eq!(
            Value::Array(parse_stringified_sequence("[1, 2]").unwrap()),
            serde_json::json!([1, 2])
        );
        // A stray quote lands the position at the offending byte.
        let (pos, reason) = parse_stringified_sequence("[1, 2\"").unwrap_err();
        assert_eq!(pos, 5, "reason: {reason}");
        // Review L1: a MULTI-LINE payload points at the ABSOLUTE byte of
        // the defect — serde's line-2 column 2 converted past the newline
        // (the stray quote is byte 5, not 1).
        let (pos, reason) = parse_stringified_sequence("[1,\n2\"").unwrap_err();
        assert_eq!(pos, 5, "reason: {reason}");
        // Review L1: leading whitespace no longer shifts the pointer —
        // the UN-trimmed string is parsed, so the position is absolute.
        let (pos, reason) = parse_stringified_sequence("  [1, 2\"").unwrap_err();
        assert_eq!(pos, 7, "reason: {reason}");
        // A clean object parse reports kind, position 0 (nothing to point at).
        let (pos, reason) = parse_stringified_sequence("{\"a\": 1}").unwrap_err();
        assert_eq!(pos, 0);
        assert!(reason.contains("object"), "reason: {reason}");
    }

    /// A stray quote after every numeric value (observed live, both specs
    /// of one read_files call) is repaired; quotes inside strings and
    /// well-formed payloads are left alone.
    #[test]
    fn stray_quotes_after_numbers_are_repaired() {
        let raw = r#"[{"max_lines": 100, "path": "C:/a/factory.rs", "start_line": 3530"}, {"max_lines": 100, "path": "b.rs", "start_line": 4010"}]"#;
        assert_eq!(
            Value::Array(parse_stringified_sequence(raw).unwrap()),
            serde_json::json!([
                {"max_lines": 100, "path": "C:/a/factory.rs", "start_line": 3530},
                {"max_lines": 100, "path": "b.rs", "start_line": 4010}
            ])
        );
        let valid = r#"[{"path": "notes: 12", "n": 1.5e3}, "x: 7\"]"]"#;
        assert_eq!(drop_stray_quotes_after_numbers(valid), None);
        // Not after an object value, or not before a delimiter: untouched.
        assert!(parse_stringified_sequence("[1, 2\"").is_err());
        assert_eq!(drop_stray_quotes_after_numbers(r#"{"a": 1"x"}"#), None);
    }

    #[test]
    fn stringified_null_dropped_from_optional_properties() {
        // Backlog 9118714a: the transport stringifies JSON null for string/
        // enum params into the literal string "null". For an OPTIONAL
        // property that string means "unset" — drop it, so the tool's
        // Option<T> deserializes to None exactly as an omitted key would.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "label": {"type": "string"},
                "note": {"type": ["string", "null"]}
            },
            "required": ["path"]
        });
        let mut args = serde_json::json!({
            "path": "src/main.rs",
            "label": "null",
            "note": "null"
        });
        drop_stringified_nulls(&schema, &mut args);
        assert_eq!(args["path"], serde_json::json!("src/main.rs"));
        assert!(args.get("label").is_none(), "optional \"null\" dropped");
        assert!(args.get("note").is_none(), "nullable-advertised \"null\" dropped");
        // Real values, JSON null, and absent keys are untouched — only the
        // exact string "null" on an optional property is the artifact.
        let mut args = serde_json::json!({
            "path": "src/main.rs",
            "label": "real value",
            "note": serde_json::Value::Null
        });
        drop_stringified_nulls(&schema, &mut args);
        assert_eq!(args["label"], serde_json::json!("real value"));
        assert!(args["note"].is_null(), "JSON null left for serde");
    }

    #[test]
    fn stringified_null_kept_for_required_properties() {
        // A REQUIRED property carrying "null" is a genuine error (the model
        // must supply a real value) — the defense must not mask it; the
        // repeat-failure circuit breaker corrects the retry.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"command": {"type": "string"}},
            "required": ["command"]
        });
        let mut args = serde_json::json!({"command": "null"});
        drop_stringified_nulls(&schema, &mut args);
        assert_eq!(args["command"], serde_json::json!("null"));
    }

    #[test]
    fn stringified_null_dropped_in_nested_array_items() {
        // file_edit's `edits` shape: an array of objects whose own optional
        // properties (count, fuzzy_whitespace) get the same treatment.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_string": {"type": "string"},
                            "count": {"type": "integer"}
                        },
                        "required": ["old_string"]
                    }
                }
            },
            "required": ["edits"]
        });
        let mut args = serde_json::json!({
            "edits": [
                {"old_string": "a", "count": "null"},
                {"old_string": "b"}
            ]
        });
        drop_stringified_nulls(&schema, &mut args);
        assert!(args["edits"][0].get("count").is_none(), "nested optional dropped");
        assert_eq!(args["edits"][0]["old_string"], serde_json::json!("a"));
        assert_eq!(args["edits"][1]["old_string"], serde_json::json!("b"));
    }

    #[test]
    fn stringified_null_dropped_through_union_branches() {
        // create_plan's `steps` shape: anyOf [string, {header, body}] — the
        // object branch's optional `body` is unset-able via "null" too.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "items": {
                        "anyOf": [
                            {"type": "string"},
                            {"type": "object", "properties": {"header": {"type": "string"}, "body": {"type": "string"}}, "required": ["header"]}
                        ]
                    }
                }
            },
            "required": ["steps"]
        });
        let mut args = serde_json::json!({
            "steps": [
                {"header": "h", "body": "null"},
                "plain string step"
            ]
        });
        drop_stringified_nulls(&schema, &mut args);
        assert!(args["steps"][0].get("body").is_none(), "union-branch optional dropped");
        assert_eq!(args["steps"][0]["header"], serde_json::json!("h"));
        assert_eq!(args["steps"][1], serde_json::json!("plain string step"));
    }

    #[test]
    fn stringified_null_unknown_properties_untouched() {
        // A property the schema does not know is the tool's business (serde
        // ignores unknown fields) — the defense does not invent knowledge.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"]
        });
        let mut args = serde_json::json!({"path": "x", "mystery": "null"});
        drop_stringified_nulls(&schema, &mut args);
        assert_eq!(args["mystery"], serde_json::json!("null"));
    }

    // A pair of test tools to exercise the registry + filter.
    struct ReadTool;
    struct WriteTool;
    struct PlanTool;
    struct MemoryTool;

    /// A second memory-category tool (the memory-write counterpart to
    /// [`MemoryTool`]'s recall), so tests can prove the Reviewer strict
    /// allow-list excludes memory MUTATIONS while base-state filters admit
    /// all memory tools.
    struct MemoryWriteStub;

    #[async_trait]
    impl Tool for ReadTool {
        fn name(&self) -> &str {
            "file_read"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Agent
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("file_read", "read a file", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("contents")
        }
    }

    #[async_trait]
    impl Tool for WriteTool {
        fn name(&self) -> &str {
            "file_write"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Agent
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("file_write", "write a file", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::NeedsApproval
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("written")
        }
    }

    #[async_trait]
    impl Tool for PlanTool {
        fn name(&self) -> &str {
            "create_plan"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Workflow
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("create_plan", "create a plan", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::NeedsApproval
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("plan created")
        }
    }

    #[async_trait]
    impl Tool for MemoryTool {
        fn name(&self) -> &str {
            "memory_recall"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Memory
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("memory_recall", "recall memory", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("recalled")
        }
    }

    #[async_trait]
    impl Tool for MemoryWriteStub {
        fn name(&self) -> &str {
            "memory_write"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Memory
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("memory_write", "write memory", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("written")
        }
    }

    struct CompleteStepTool;

    #[async_trait]
    impl Tool for CompleteStepTool {
        fn name(&self) -> &str {
            "complete_step"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Workflow
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("complete_step", "complete a step", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::NeedsApproval
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("step completed")
        }
    }

    struct FinishTool;

    #[async_trait]
    impl Tool for FinishTool {
        fn name(&self) -> &str {
            "finish"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Workflow
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("finish", "finish the review", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("finished")
        }
    }

    struct UpdatePlanTool;

    #[async_trait]
    impl Tool for UpdatePlanTool {
        fn name(&self) -> &str {
            "update_plan"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Workflow
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("update_plan", "edit the active plan", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("plan updated")
        }
    }

    struct AbandonPlanTool;

    #[async_trait]
    impl Tool for AbandonPlanTool {
        fn name(&self) -> &str {
            "abandon_plan"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Workflow
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new(
                "abandon_plan",
                "abandon the active plan",
                serde_json::json!({}),
            )
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("plan abandoned")
        }
    }

    struct SkillStartTool;

    #[async_trait]
    impl Tool for SkillStartTool {
        fn name(&self) -> &str {
            "skill_start"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Workflow
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("skill_start", "start a skill", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("skill started")
        }
    }

    struct SkillEndTool;

    #[async_trait]
    impl Tool for SkillEndTool {
        fn name(&self) -> &str {
            "skill_end"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Workflow
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("skill_end", "end the active skill", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("skill ended")
        }
    }

    /// A stub `spawn_agent` tool for filter tests — Agent category +
    /// NeedsApproval, mirroring the real tool's safety posture so the filter
    /// gating (visible in all base states) is exercised against the registry.
    struct SpawnAgentStub;

    #[async_trait]
    impl Tool for SpawnAgentStub {
        fn name(&self) -> &str {
            "spawn_agent"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Agent
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new("spawn_agent", "spawn a subagent", serde_json::json!({}))
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::NeedsApproval
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("spawned")
        }
    }

    /// A stub `write_review_report` tool for filter tests — Agent category +
    /// AutoRun, mirroring the real tool. It must NEVER appear in any filter
    /// other than the reviewer allow-list (reviewer-only authorship).
    struct WriteReviewReportStub;

    #[async_trait]
    impl Tool for WriteReviewReportStub {
        fn name(&self) -> &str {
            "write_review_report"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Agent
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new(
                "write_review_report",
                "write a review report",
                serde_json::json!({}),
            )
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("report written")
        }
    }

    fn registry() -> ToolRegistry {
        let mut r = ToolRegistry::new();
        r.register(Box::new(ReadTool));
        r.register(Box::new(WriteTool));
        r.register(Box::new(PlanTool));
        r.register(Box::new(CompleteStepTool));
        r.register(Box::new(FinishTool));
        r.register(Box::new(UpdatePlanTool));
        r.register(Box::new(AbandonPlanTool));
        r.register(Box::new(SkillStartTool));
        r.register(Box::new(SkillEndTool));
        r.register(Box::new(SpawnAgentStub));
        r.register(Box::new(WriteReviewReportStub));
        r.register(Box::new(MemoryTool));
        r.register(Box::new(MemoryWriteStub));
        // The real BacklogAddTool — the filter-visibility regression must
        // exercise the shipped tool's name/category, not a stub. The store
        // points at a never-written path; schema listing never executes, so
        // the store stays an empty in-memory instance.
        r.register(Box::new(
            crate::app::tool::workflow::backlog::BacklogAddTool::new(
                std::sync::Arc::new(tokio::sync::Mutex::new(crate::app::backlog::BacklogStore::open(
                    std::path::PathBuf::from("test-backlog-never-written.json"),
                ))),
                None,
            ),
        ));
        // The real BacklogStatusTool — same rationale as above: the
        // all-state visibility regression must exercise the shipped tool.
        r.register(Box::new(
            crate::app::tool::workflow::backlog::BacklogStatusTool::new(
                std::sync::Arc::new(tokio::sync::Mutex::new(crate::app::backlog::BacklogStore::open(
                    std::path::PathBuf::from("test-backlog-never-written.json"),
                ))),
                None,
            ),
        ));
        // The real BacklogListTool — same rationale: the read-only-query
        // visibility regression must exercise the shipped tool.
        r.register(Box::new(
            crate::app::tool::workflow::backlog::BacklogListTool::new(std::sync::Arc::new(
                tokio::sync::Mutex::new(crate::app::backlog::BacklogStore::open(
                    std::path::PathBuf::from("test-backlog-never-written.json"),
                )),
            )),
        ));
        r
    }

    #[test]
    fn planning_filter_hides_write_tools_until_a_plan_exists() {
        // HARD RULE: no changes without a plan. In Planning, only read
        // (AutoRun) tools + create_plan are visible; every mutation is hidden
        // so the agent cannot change the project before planning.
        let r = registry();
        let caps = Capabilities::openai();
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Planning)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.contains(&"file_read".to_string())); // read tool
        assert!(names.contains(&"create_plan".to_string())); // the way forward
        assert!(!names.contains(&"file_write".to_string())); // hidden: mutation
        assert!(!names.contains(&"file_edit".to_string())); // hidden: mutation
        assert!(!names.contains(&"shell".to_string())); // hidden: mutation
        assert!(!names.contains(&"git".to_string())); // hidden: can commit
                                                      // spawn_agent IS visible in Planning — the agent may fan out
                                                      // read-only/review subagents from any state (it stays NeedsApproval,
                                                      // so each spawn still prompts). The subagent's tool surface is
                                                      // intersected with the parent's current filter at spawn time, so a
                                                      // subagent spawned from Planning can't reach file_edit/shell/git.
        assert!(names.contains(&"spawn_agent".to_string()));
        assert!(!names.contains(&"complete_step".to_string())); // not in Planning
        assert!(!names.contains(&"update_plan".to_string())); // not in Planning
                                                              // skill_start IS available in Planning — skills may be started from
                                                              // Planning or Complete (validated against the registry's available_in).
        assert!(names.contains(&"skill_start".to_string()));
        assert!(names.contains(&"memory_recall".to_string())); // always
    }

    /// The `image_*` family must be visible in the Planning and Complete
    /// workflow states: it is read-only w.r.t. the project — it reads an image
    /// inside the sandbox and calls the vision model — so the plan-first rule
    /// ("no changes without a plan") does not justify hiding it, and a plan
    /// that must account for an attached screenshot or design mockup cannot
    /// look at the image until a plan exists. The family stays
    /// `NeedsApproval`, so every call still prompts: the approval gate — not
    /// state visibility — is the guard (the same reasoning as the Browser
    /// arms).
    ///
    /// Regression for the two `ToolCategory::Agent` arms of
    /// [`ToolFilter::allows`]. Exercises the REAL tools (real constructors →
    /// real name/category/safety/deferred_group) and enumerates the family out
    /// of the registry, so a renamed or added member stays covered instead of
    /// a hardcoded name list.
    #[test]
    fn image_family_visible_in_planning_and_complete() {
        // Local vision stub — the property under test is name/category/safety,
        // so the describer never has to return anything meaningful.
        // `is_configured` keeps its `true` default, so the tools are available.
        struct StubVision;
        #[async_trait]
        impl crate::provider::vision::ImageDescriber for StubVision {
            async fn describe_image(
                &self,
                _image_url: &str,
                _prompt: &str,
            ) -> crate::error::Result<String> {
                Ok(String::new())
            }
        }

        let mut r = registry();
        let vision: std::sync::Arc<dyn crate::provider::vision::ImageDescriber> =
            std::sync::Arc::new(StubVision);
        let dir = tempfile::tempdir().unwrap();
        let sandbox = crate::tool::agent::sandbox::Sandbox::new(dir.path()).unwrap();
        use crate::tool::agent::image_tools::tools as img;
        for tool in [
            Box::new(img::ImageUiToArtifactTool::new(sandbox.clone(), vision.clone()))
                as Box<dyn Tool>,
            Box::new(img::ImageExtractTextTool::new(sandbox.clone(), vision.clone()))
                as Box<dyn Tool>,
            Box::new(img::ImageDiagnoseErrorTool::new(sandbox.clone(), vision.clone()))
                as Box<dyn Tool>,
            Box::new(img::ImageUnderstandDiagramTool::new(sandbox.clone(), vision.clone()))
                as Box<dyn Tool>,
            Box::new(img::ImageAnalyzeChartTool::new(sandbox.clone(), vision.clone()))
                as Box<dyn Tool>,
            Box::new(img::ImageUiDiffTool::new(sandbox.clone(), vision.clone())) as Box<dyn Tool>,
            Box::new(img::ImageAnalysisTool::new(sandbox, vision)) as Box<dyn Tool>,
        ] {
            r.register(tool);
        }

        // Enumerate the family from the registry itself — never a hardcoded
        // name list, which would silently miss a new or renamed tool.
        let image_names: Vec<String> = r
            .iter()
            .map(|t| t.name().to_string())
            .filter(|n| n.starts_with("image_"))
            .collect();
        assert_eq!(
            image_names.len(),
            7,
            "fixture must carry the whole family: {image_names:?}"
        );

        let caps = Capabilities::openai();

        // Discoverability: while the group is still hidden, the index must
        // advertise `image` in both states. (A group whose tools the filter
        // denies is dropped from the index — a load_tools door onto nothing.)
        for (state, filter) in [
            ("Planning", ToolFilter::Planning),
            ("Complete", ToolFilter::Complete),
        ] {
            assert!(
                r.hidden_groups_for(&filter)
                    .iter()
                    .any(|(g, _)| g == "image"),
                "the image group must be advertised in {state}"
            );
        }

        // Reveal the group once; from here the family is held back only by the
        // per-state filter.
        r.load_group("image");

        // Fixture sanity: in Executing the family is visible today — so a
        // failure below is the state gate, not a broken fixture.
        let executing: Vec<String> = r
            .schemas(&caps, &ToolFilter::Executing)
            .into_iter()
            .map(|s| s.name)
            .collect();
        for n in &image_names {
            assert!(
                executing.contains(n),
                "{n} visible in Executing (fixture sanity)"
            );
        }

        for (state, filter) in [
            ("Planning", ToolFilter::Planning),
            ("Complete", ToolFilter::Complete),
        ] {
            let names: Vec<String> = r
                .schemas(&caps, &filter)
                .into_iter()
                .map(|s| s.name)
                .collect();
            // The whole family is in the surface.
            for n in &image_names {
                assert!(names.contains(n), "{n} must be visible in {state}");
            }
            // HARD RULE survives: the mutating tools stay hidden — no changes
            // without a plan.
            for m in ["file_write", "file_edit", "shell", "git"] {
                assert!(
                    !names.contains(&m.to_string()),
                    "{m} must stay hidden in {state} (no changes without a plan)"
                );
            }
            // Visibility never drops the approval prompt.
            for n in &image_names {
                assert_eq!(
                    r.get(n).expect("registered above").safety(),
                    SafetyLevel::NeedsApproval,
                    "{n} must stay NeedsApproval"
                );
            }
        }
    }

    #[test]
    fn executing_filter_includes_everything() {
        let r = registry();
        let caps = Capabilities::openai();
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Executing)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.contains(&"file_read".to_string()));
        assert!(names.contains(&"file_write".to_string()));
        // create_plan IS available in Executing — the agent can abandon a
        // stale/wrong plan and replan. (It overwrites the in-flight plan.)
        assert!(names.contains(&"create_plan".to_string()));
        // complete_step + update_plan ARE available in Executing.
        assert!(names.contains(&"complete_step".to_string()));
        assert!(names.contains(&"update_plan".to_string()));
        // finish is NOT available in Executing — it's the Reviewing→Complete
        // exit gate, only meaningful once all steps are done.
        assert!(!names.contains(&"finish".to_string()));
        // skill_start is NOT available in Executing — skills are only
        // startable from Complete or Planning.
        assert!(!names.contains(&"skill_start".to_string()));
        assert!(names.contains(&"memory_recall".to_string()));
    }

    #[test]
    fn trusted_mcp_tools_never_widen_read_only_state_visibility() {
        // Per-server trust is APPROVAL-only: a trusted MCP tool (AutoRun
        // safety, mcp__ name) must stay hidden in Planning/Complete/research
        // — the plan-first gates never widen — while Executing still admits
        // it (its calls skip the per-call prompt per the trust flag).
        for name in ["mcp__fs__echo", "mcp__fs__get_prompt"] {
            assert!(
                !ToolFilter::Planning.allows(ToolCategory::Agent, SafetyLevel::AutoRun, name),
                "trusted mcp tool {name} hidden in Planning"
            );
            assert!(
                !ToolFilter::Complete.allows(ToolCategory::Agent, SafetyLevel::AutoRun, name),
                "trusted mcp tool {name} hidden in Complete"
            );
            assert!(
                !ToolFilter::ExecutingResearch.allows(
                    ToolCategory::Agent,
                    SafetyLevel::AutoRun,
                    name
                ),
                "trusted mcp tool {name} hidden in research"
            );
            assert!(
                ToolFilter::Executing.allows(ToolCategory::Agent, SafetyLevel::AutoRun, name),
                "trusted mcp tool {name} visible in Executing"
            );
        }
        // Untrusted MCP tools (NeedsApproval) were already excluded by the
        // safety gate — trust does not change their state story.
        assert!(!ToolFilter::Complete.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "mcp__fs__echo"
        ));
        // A NON-mcp AutoRun tool keeps its read-only-state visibility — the
        // exclusion is mcp__-specific, so built-ins are unaffected.
        assert!(ToolFilter::Planning.allows(ToolCategory::Agent, SafetyLevel::AutoRun, "search"));
        assert!(ToolFilter::Complete.allows(ToolCategory::Agent, SafetyLevel::AutoRun, "git_read"));
    }

    #[test]
    fn complete_filter_hides_writes_until_a_new_plan() {
        // HARD RULE: no changes without a plan, even after the previous plan
        // completed. Only read tools + create_plan are visible — to make a
        // follow-up change, the agent must plan first.
        let r = registry();
        let caps = Capabilities::openai();
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Complete)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.contains(&"file_read".to_string())); // read tool
        assert!(names.contains(&"create_plan".to_string())); // can start a new plan
        assert!(!names.contains(&"file_write".to_string())); // hidden: mutation
        assert!(!names.contains(&"file_edit".to_string())); // hidden: mutation
        assert!(!names.contains(&"shell".to_string())); // hidden: mutation
                                                        // spawn_agent IS visible in Complete — the agent may fan out
                                                        // read-only/review subagents from Complete too (stays NeedsApproval).
        assert!(names.contains(&"spawn_agent".to_string()));
        assert!(!names.contains(&"complete_step".to_string())); // previous plan is done
        assert!(!names.contains(&"update_plan".to_string())); // no active plan to edit
                                                              // finish is NOT available in Complete — the review is already closed
                                                              // out (finish is the Reviewing→Complete gate, already used).
        assert!(!names.contains(&"finish".to_string()));
        // skill_start IS available in Complete — a finished plan is when the
        // user may want to run a skill (e.g. merge_to_main).
        assert!(names.contains(&"skill_start".to_string()));
        assert!(names.contains(&"memory_recall".to_string())); // always
    }

    /// A tool that reports itself unavailable — stands in for an image tool
    /// with no vision model.
    struct UnavailableTool;

    #[async_trait]
    impl Tool for UnavailableTool {
        fn name(&self) -> &str {
            "unavailable_tool"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Agent
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new(
                "unavailable_tool",
                "never advertised",
                serde_json::json!({}),
            )
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::AutoRun
        }
        fn available(&self) -> bool {
            false
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::error("not configured")
        }
    }

    #[test]
    fn explicit_allow_list_bypasses_deferral() {
        // A skill or reviewer spawn that NAMES a deferred tool has already
        // decided the agent needs it — making it spend a turn on load_tools
        // to reach a tool it was handed would be absurd. Workflow states,
        // which admit by category rather than by roster, never bypass.
        let skill = ToolFilter::Skill(vec!["offscreen_browser_eval".to_string()]);
        assert!(skill.explicitly_names("offscreen_browser_eval"));
        assert!(!skill.explicitly_names("offscreen_browser_click"));

        let reviewer = ToolFilter::Reviewer(vec!["offscreen_browser_snapshot".to_string()]);
        assert!(reviewer.explicitly_names("offscreen_browser_snapshot"));

        for f in [
            ToolFilter::Planning,
            ToolFilter::Executing,
            ToolFilter::ExecutingResearch,
            ToolFilter::Reviewing,
            ToolFilter::Complete,
        ] {
            assert!(
                !f.explicitly_names("offscreen_browser_eval"),
                "{f:?} admits by category, never by explicit roster"
            );
        }
    }

    #[test]
    fn research_filter_hides_source_mutating_file_tools() {
        // A research plan produces no source-code changes by definition, so
        // the gate enforces what the prompt only asserts — and stops paying
        // ~780 tokens per turn for schemas the plan must not use.
        for name in [
            "file_edit",
            "multi_edit",
            "file_write",
            "file_append",
            "convert_line_endings",
        ] {
            assert!(
                ToolFilter::Executing.allows(ToolCategory::Agent, SafetyLevel::NeedsApproval, name),
                "{name} is available while executing an implementation plan"
            );
            assert!(
                !ToolFilter::ExecutingResearch.allows(
                    ToolCategory::Agent,
                    SafetyLevel::NeedsApproval,
                    name
                ),
                "{name} is hidden while executing a research plan"
            );
        }
        // Investigation still needs to run and read things — shell, git and
        // the read tools stay. (This is a nudge + a token saving, not a
        // sandbox: shell can still write a file if the model insists.)
        for (name, safety) in [
            ("shell", SafetyLevel::NeedsApproval),
            ("git", SafetyLevel::NeedsApproval),
            ("file_read", SafetyLevel::AutoRun),
            ("read_files", SafetyLevel::AutoRun),
            ("search", SafetyLevel::AutoRun),
        ] {
            assert!(
                ToolFilter::ExecutingResearch.allows(ToolCategory::Agent, safety, name),
                "{name} stays available on a research plan"
            );
        }
    }

    // The browser deferred-group seam (backlog 3cc97a3d): after
    // load_tools("browser"), the revealed tools must be per-state visible
    // (they are research-class — the allows() arms say so) — the ungated
    // regression guard for the contract the feature-gated factory tests
    // cover deep. Fake tool table: category/safety are the property under
    // test; the real Chromium stack is not needed.
    struct FakeBrowserTool;
    #[async_trait]
    impl Tool for FakeBrowserTool {
        fn name(&self) -> &str {
            "browser_navigate_fixture"
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Browser
        }
        fn schema(&self) -> ToolSchema {
            ToolSchema::new(
                "browser_navigate_fixture",
                "fixture: navigate a page",
                serde_json::json!({}),
            )
        }
        fn safety(&self) -> SafetyLevel {
            SafetyLevel::NeedsApproval
        }
        async fn execute(&self, _args: Value) -> ToolResult {
            ToolResult::success("navigated")
        }
        fn deferred_group(&self) -> Option<&str> {
            Some("browser")
        }
    }

    #[test]
    fn revealed_browser_tools_visible_in_every_state() {
        let mut r = registry();
        r.register(Box::new(FakeBrowserTool));

        // While hidden, the index advertises the browser group in both
        // plan-first states (the load_tools door must open onto something).
        let caps = Capabilities::openai();
        for (state, filter) in [
            ("Planning", ToolFilter::Planning),
            ("Complete", ToolFilter::Complete),
        ] {
            assert!(
                r.hidden_groups_for(&filter)
                    .iter()
                    .any(|(g, _)| g == "browser"),
                "the browser group must be advertised in {state}"
            );
        }

        r.load_group("browser");

        for filter in [
            ToolFilter::Planning,
            ToolFilter::Executing,
            ToolFilter::ExecutingResearch,
            ToolFilter::PlanFrozen,
            ToolFilter::Reviewing,
            ToolFilter::Complete,
        ] {
            let names: Vec<String> = r
                .schemas(&caps, &filter)
                .into_iter()
                .map(|s| s.name)
                .collect();
            assert!(
                names.iter().any(|n| n == "browser_navigate_fixture"),
                "revealed browser tools must be visible in {filter:?}"
            );
            assert!(
                filter.allows(
                    ToolCategory::Browser,
                    SafetyLevel::NeedsApproval,
                    "browser_navigate_fixture"
                ),
                "revealed browser tools must be callable in {filter:?}"
            );
        }
        // The plan-first hard rule survives the carve-out: mutations stay hidden.
        let plan_names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Planning)
            .into_iter()
            .map(|s| s.name)
            .collect();
        for m in ["file_write", "file_edit", "shell", "git"] {
            assert!(
                !plan_names.contains(&m.to_string()),
                "{m} must stay hidden in Planning (no changes without a plan)"
            );
        }
        // Visibility never drops the approval prompt.
        assert_eq!(
            r.get("browser_navigate_fixture")
                .expect("registered above")
                .safety(),
            SafetyLevel::NeedsApproval,
            "visibility never drops the approval prompt"
        );
    }

    #[test]
    fn browser_tools_available_in_every_base_state() {
        // Browser tools drive the user-visible Browser tab (child WebView2 via
        // CDP) or headless pages — they never mutate project files, so the
        // "no changes without a plan" rule does NOT apply to them. Mutating
        // ones (navigate/click/type/eval) are NeedsApproval and prompt the
        // user on every call — the approval gate is the guard, in every state.
        // Regression: these used to be hidden in Planning/Complete
        // (AutoRun-only) and Reviewing (all browser tools), so the agent could
        // never navigate the visible tab when the user asked between tasks.
        for name in [
            "browser_navigate",
            "browser_click",
            "browser_type",
            "browser_eval",
        ] {
            assert!(
                ToolFilter::Planning.allows(
                    ToolCategory::Browser,
                    SafetyLevel::NeedsApproval,
                    name
                ),
                "{name} is available in Planning"
            );
            assert!(
                ToolFilter::Executing.allows(
                    ToolCategory::Browser,
                    SafetyLevel::NeedsApproval,
                    name
                ),
                "{name} is available while executing"
            );
            assert!(
                ToolFilter::Reviewing.allows(
                    ToolCategory::Browser,
                    SafetyLevel::NeedsApproval,
                    name
                ),
                "{name} is available during the closing sequence"
            );
            assert!(
                ToolFilter::Complete.allows(
                    ToolCategory::Browser,
                    SafetyLevel::NeedsApproval,
                    name
                ),
                "{name} is available after the plan completes"
            );
        }
        // The genuinely read-only browser tools stay available everywhere too
        // (offscreen_browser_navigate below is a mutation — NeedsApproval).
        for name in ["browser_snapshot", "offscreen_browser_list_pages"] {
            for filter in [
                ToolFilter::Planning,
                ToolFilter::Executing,
                ToolFilter::Reviewing,
                ToolFilter::Complete,
            ] {
                assert!(
                    filter.allows(ToolCategory::Browser, SafetyLevel::AutoRun, name),
                    "{name} is available in {filter:?}"
                );
            }
        }
        // The offscreen mutating tools are pinned at their real safety level
        // (NeedsApproval, per safety_levels_are_set in tool/browser/mod.rs)
        // across the four base states — they prompt on every call.
        for name in ["offscreen_browser_navigate", "offscreen_browser_eval"] {
            for filter in [
                ToolFilter::Planning,
                ToolFilter::Executing,
                ToolFilter::Reviewing,
                ToolFilter::Complete,
            ] {
                assert!(
                    filter.allows(ToolCategory::Browser, SafetyLevel::NeedsApproval, name),
                    "{name} is available in {filter:?}"
                );
            }
        }
        // The tools Reviewing actually needs are untouched.
        assert!(ToolFilter::Reviewing.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "file_edit"
        ));
        assert!(ToolFilter::Reviewing.allows(
            ToolCategory::Workflow,
            SafetyLevel::AutoRun,
            "finish"
        ));
    }

    #[test]
    fn unavailable_tools_are_registered_but_never_advertised() {
        // `available()` is a RUNTIME gate applied in schemas(), not a
        // registration gate: the tool stays reachable in the registry (so a
        // config toggle needs no rebuild) but costs zero context until its
        // dependency exists.
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(UnavailableTool));
        assert!(
            registry.get("unavailable_tool").is_some(),
            "still registered"
        );
        let caps = Capabilities::openai();
        for filter in [
            ToolFilter::Planning,
            ToolFilter::Executing,
            ToolFilter::Reviewing,
            ToolFilter::Complete,
        ] {
            let names: Vec<String> = registry
                .schemas(&caps, &filter)
                .into_iter()
                .map(|s| s.name)
                .collect();
            assert!(
                names.is_empty(),
                "{filter:?} must not advertise an unavailable tool, got: {names:?}"
            );
        }
    }

    #[test]
    fn spawn_agent_visible_in_all_base_states() {
        // The refined subagent permission model: ALL workflow states can spawn
        // subagents (so the agent can fan out read-only/review work from any
        // state). spawn_agent is NeedsApproval, so each spawn still prompts —
        // visibility here is not auto-execution. The subagent's tool surface is
        // intersected with the parent's current filter at spawn time (handled
        // in the IPC spawner), so a subagent spawned from Planning can't reach
        // file_edit/shell/git even though spawn_agent itself is visible.
        assert!(ToolFilter::Planning.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "spawn_agent"
        ));
        assert!(ToolFilter::Executing.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "spawn_agent"
        ));
        assert!(ToolFilter::Reviewing.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "spawn_agent"
        ));
        assert!(ToolFilter::Complete.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "spawn_agent"
        ));
        // A read tool is still AutoRun-visible everywhere (sanity).
        assert!(ToolFilter::Planning.allows(
            ToolCategory::Agent,
            SafetyLevel::AutoRun,
            "file_read"
        ));
        // And a NeedsApproval mutation (file_edit) is still hidden in the
        // read-only states — spawn_agent is the only NeedsApproval Agent tool
        // visible in Planning/Complete.
        assert!(!ToolFilter::Planning.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "file_edit"
        ));
        assert!(!ToolFilter::Complete.allows(
            ToolCategory::Agent,
            SafetyLevel::NeedsApproval,
            "file_edit"
        ));
    }

    #[test]
    fn reviewing_filter_exposes_closing_tools() {
        // The plan is done; the review→fix→commit closing sequence is in
        // flight. ALL agent tools are visible (the test registry has
        // file_read + file_write; file_write is NeedsApproval, so its
        // visibility proves the Agent => true arm — the closing tools
        // spawn_agent/git/file_edit/shell would be visible too in the real
        // registry). finish is the ONLY workflow tool beyond ask_user/
        // current_plan — the plan is done, so complete_step/create_plan/
        // update_plan are hidden.
        let r = registry();
        let caps = Capabilities::openai();
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Reviewing)
            .into_iter()
            .map(|s| s.name)
            .collect();
        // Agent tools are visible — including NeedsApproval ones (file_write),
        // which proves the closing-sequence write/exec tools would be visible.
        assert!(names.contains(&"file_read".to_string()));
        assert!(names.contains(&"file_write".to_string()));
        // finish IS visible — it's the Reviewing→Complete exit gate.
        assert!(names.contains(&"finish".to_string()));
        // abandon_plan IS visible — the escape hatch: an un-completable
        // review can be abandoned (pops the finished plan → Planning), so the
        // agent is never stuck in Reviewing.
        assert!(names.contains(&"abandon_plan".to_string()));
        // Plan-lifecycle tools are NOT — the plan is finished. EXCEPTION:
        // update_plan IS visible (regression_test-only — the workflow method
        // rejects title/goal/context/steps in Reviewing): the test name is
        // often only known after running tests, and finish needs it.
        assert!(!names.contains(&"complete_step".to_string()));
        assert!(!names.contains(&"create_plan".to_string()));
        assert!(names.contains(&"update_plan".to_string()));
        assert!(!names.contains(&"skill_start".to_string()));
        assert!(names.contains(&"memory_recall".to_string())); // always
        // Backlog tools ARE available during the closing sequence
        // (2026-12-30 reversal of the 2026-09-04 decision): user
        // queue requests are never blocked mid-review.
        assert!(names.contains(&"backlog_add".to_string()));
        assert!(names.contains(&"backlog_status".to_string()));
        assert!(names.contains(&"backlog_list".to_string()));
    }

    #[test]
    fn plan_frozen_allows_finish_and_the_executing_surface() {
        // The plan-frozen ADVERTISEMENT: the Executing surface plus `finish`,
        // so the Executing→Reviewing transition changes no schema bytes (the
        // tools array rides at the head of the request body — any byte change
        // resets the provider prefix cache). Dispatch still enforces the
        // per-state rules; this filter only freezes what the model can SEE.
        let r = registry();
        let caps = Capabilities::openai();
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::PlanFrozen)
            .into_iter()
            .map(|s| s.name)
            .collect();
        // finish IS advertised — the Reviewing exit must already be in the
        // frozen array so the transition to Reviewing adds nothing.
        assert!(names.contains(&"finish".to_string()));
        // The full Executing workflow surface stays advertised (during
        // Reviewing these are rejected at dispatch — advertisement ≠
        // enforcement).
        assert!(names.contains(&"complete_step".to_string()));
        assert!(names.contains(&"create_plan".to_string()));
        assert!(names.contains(&"update_plan".to_string()));
        assert!(names.contains(&"abandon_plan".to_string()));
        assert!(names.contains(&"backlog_add".to_string()));
        assert!(names.contains(&"backlog_status".to_string()));
        assert!(names.contains(&"backlog_list".to_string()));
        // Agent tools visible (file_write is NeedsApproval — proves
        // Agent => true, i.e. the closing-sequence write/exec tools would be
        // visible in the real registry too).
        assert!(names.contains(&"file_write".to_string()));
        // skill_start is NOT in the frozen surface (Executing doesn't have
        // it; adding it would widen what Executing-phase requests advertise).
        assert!(!names.contains(&"skill_start".to_string()));
        assert!(names.contains(&"memory_recall".to_string())); // always
    }

    #[test]
    fn plan_frozen_differs_from_executing_only_by_finish() {
        // The frozen surface must be EXACTLY Executing ∪ {finish}: anything
        // more would advertise tools Executing never showed; anything less
        // would re-introduce an array change at the Reviewing transition.
        let r = registry();
        let caps = Capabilities::openai();
        let mut executing: Vec<String> = r
            .schemas(&caps, &ToolFilter::Executing)
            .into_iter()
            .map(|s| s.name)
            .collect();
        let mut frozen: Vec<String> = r
            .schemas(&caps, &ToolFilter::PlanFrozen)
            .into_iter()
            .map(|s| s.name)
            .collect();
        executing.sort();
        frozen.sort();
        executing.push("finish".to_string());
        executing.sort();
        assert_eq!(executing, frozen);
    }

    #[test]
    fn plan_frozen_never_admits_write_review_report() {
        // HARD RULE: a review report can only be authored by a spawned
        // reviewer. The plan-frozen advertisement must not widen that — the
        // check sits ahead of the category match in allows().
        assert!(!ToolFilter::PlanFrozen.allows(
            ToolCategory::Agent,
            SafetyLevel::AutoRun,
            "write_review_report"
        ));
    }

    /// skill_start must be visible in Complete and Planning (the states a skill
    /// may be started from, per the registry's available_in), and hidden in
    /// Executing. The Planning-state availability is also enforced by the
    /// SkillStartTool itself (it checks the registry's available_in list).
    #[test]
    fn skill_start_gating() {
        let r = registry();
        let caps = Capabilities::openai();
        let visible = |f: ToolFilter| {
            r.schemas(&caps, &f)
                .into_iter()
                .any(|s| s.name == "skill_start")
        };
        assert!(visible(ToolFilter::Planning), "visible in Planning");
        assert!(!visible(ToolFilter::Executing), "hidden in Executing");
        assert!(visible(ToolFilter::Complete), "visible in Complete");
    }

    /// `skill_reload` must be ALLOWED in every workflow state AND inside
    /// skills: a skill file can be hand-edited at any moment, and the registry
    /// is otherwise loaded only once, at app startup. The arms are explicit
    /// name allow-lists, so forgetting one silently hides the tool from the
    /// model — this is the regression for that failure mode.
    ///
    /// Asserted against [`ToolFilter::allows`] (the gate itself) rather than a
    /// schema listing from the test `registry()`: that helper holds hand-written
    /// stubs for the skill lifecycle tools, so a schema assertion would test the
    /// stub instead of the arm. Registration is pinned separately, by the
    /// factory's expected-tool-name set.
    #[test]
    fn skill_reload_allowed_in_every_state_and_inside_skills() {
        let v = |f: ToolFilter| {
            f.allows(ToolCategory::Workflow, SafetyLevel::AutoRun, "skill_reload")
        };
        assert!(v(ToolFilter::Planning), "allowed in Planning");
        assert!(v(ToolFilter::Executing), "allowed in Executing");
        assert!(
            v(ToolFilter::ExecutingResearch),
            "allowed in ExecutingResearch"
        );
        assert!(
            v(ToolFilter::PlanFrozen),
            "allowed on the frozen surface — this IS the surface during Executing"
        );
        assert!(v(ToolFilter::Reviewing), "allowed in Reviewing");
        assert!(v(ToolFilter::Complete), "allowed in Complete");
        assert!(
            v(ToolFilter::Skill(vec![])),
            "allowed inside a skill (always-available set, empty allow-list)"
        );
        assert!(
            !v(ToolFilter::Reviewer(vec!["file_read".into()])),
            "a reviewer must not get skill_reload implicitly — its arm is a literal allow-list"
        );
    }

    /// `skill_create` — authoring a skill file — is EXECUTING-ONLY in the base
    /// states (the user's requirement). PlanFrozen carries it because that IS
    /// the advertised surface while a plan is active; the per-state arms are
    /// what decide (a call during Reviewing is rejected at dispatch with the
    /// state named). A SKILL may grant it, but only by naming it in its
    /// allow-list (the create_skill overlay, backlog 1b4dfad3) — an unlisted
    /// skill gets nothing, and the subagent surface never gets it at all.
    #[test]
    fn skill_create_is_executing_only_unless_a_skill_names_it() {
        let v = |f: ToolFilter| {
            f.allows(ToolCategory::Workflow, SafetyLevel::AutoRun, "skill_create")
        };
        assert!(v(ToolFilter::Executing), "allowed in Executing");
        assert!(
            v(ToolFilter::ExecutingResearch),
            "allowed in ExecutingResearch — a skill file is a .coding artifact, not source"
        );
        assert!(v(ToolFilter::PlanFrozen), "advertised on the frozen surface");
        assert!(!v(ToolFilter::Planning), "hidden in Planning");
        assert!(!v(ToolFilter::Reviewing), "hidden in Reviewing");
        assert!(!v(ToolFilter::Complete), "hidden in Complete");
        assert!(
            !v(ToolFilter::Skill(vec![])),
            "hidden inside a skill that does not name it — an overlay is not the Executing state"
        );
        assert!(
            v(ToolFilter::Skill(vec!["skill_create".into()])),
            "an explicit allow-list entry IS the grant (the create_skill overlay, backlog 1b4dfad3)"
        );
        assert!(
            !v(ToolFilter::Reviewer(vec!["skill_create".into()])),
            "the reviewer never authors skills"
        );
    }

    /// The FULL read-only surface is ALWAYS available inside a skill — with an
    /// EMPTY allow-list (backlog 834ec126). Pre-fix the Skill arm granted only
    /// `ToolCategory::Memory` wholesale, so every read tool (category Agent,
    /// safety AutoRun) needed an explicit allow-list entry — and `read_files`
    /// was REJECTED inside merge_to_main, forcing a Get-Content shell workaround
    /// while reading `.coding/knowledge/**` for landing-record supersedes. Reads
    /// are the same surface a `role: "reviewer"` sub-agent gets. The write side
    /// (every mutating tool is NeedsApproval) stays behind the allow-list.
    #[test]
    fn skill_state_grants_the_full_read_surface() {
        let read = |name: &str| {
            ToolFilter::Skill(vec![]).allows(ToolCategory::Agent, SafetyLevel::AutoRun, name)
        };
        for name in [
            "read_files",
            "search",
            "search_read",
            "expand_result",
            "git_read",
            "web_fetch",
            "list_models",
            "graph_search",
            "graph_context",
            "graph_impact",
            "graph_path",
        ] {
            assert!(
                read(name),
                "{name} is read-only (Agent + AutoRun) and must be allowed inside a skill \
                 even with an EMPTY allow-list"
            );
        }
        // The write side is unchanged: mutating tools stay NeedsApproval and
        // still need their allow-list entry.
        let write = |name: &str| {
            ToolFilter::Skill(vec![]).allows(ToolCategory::Agent, SafetyLevel::NeedsApproval, name)
        };
        for name in [
            "file_edit",
            "multi_edit",
            "file_write",
            "file_append",
            "convert_line_endings",
            "shell",
            "git",
            "spawn_agent",
        ] {
            assert!(
                !write(name),
                "{name} mutates and must stay behind the allow-list inside a skill"
            );
        }
        // The reviewer-report channel keeps its own guard: naming it in a
        // skill allow-list must still not grant it.
        // A TRUSTED MCP tool is AutoRun for APPROVAL only: the name stays
        // excluded from the read grant, exactly as in the base-state arms
        // (Planning/Complete) — per-server trust must never widen a skill's
        // tool surface (review: trust ≠ state visibility).
        assert!(
            !read("mcp__server__tool"),
            "a trusted mcp__ tool is AutoRun for approval only — never auto-granted by state"
        );
    }

    /// The skill's exits — skill_end + abandon_skill — are ALWAYS available
    /// while a skill is active (user report 2027-01-24: "skill_end is always
    /// allowed during a skill. Not having that is silly"). A skill file that
    /// forgets to list them must never trap the agent mid-skill: pre-fix the
    /// Skill arm fell through to the allow-list, so an allow-list without the
    /// exits hid the only way out (while the injected skill prompt still
    /// advertised both). Base states keep them hidden (only meaningful
    /// mid-skill) and the reviewer arm stays a strict allow-list.
    #[test]
    fn skill_exits_are_always_available_inside_a_skill() {
        for name in ["skill_end", "abandon_skill"] {
            let v =
                |f: ToolFilter| f.allows(ToolCategory::Workflow, SafetyLevel::AutoRun, name);
            assert!(
                v(ToolFilter::Skill(vec![])),
                "{name} must be allowed inside a skill even with an EMPTY allow-list"
            );
            assert!(
                !v(ToolFilter::Planning),
                "{name} is only meaningful mid-skill — hidden in Planning"
            );
            assert!(!v(ToolFilter::Executing), "{name} hidden in Executing");
            assert!(!v(ToolFilter::Reviewing), "{name} hidden in Reviewing");
            assert!(!v(ToolFilter::Complete), "{name} hidden in Complete");
            assert!(
                !v(ToolFilter::Reviewer(vec![])),
                "{name} must not be implicitly granted to a reviewer"
            );
        }
    }

    /// backlog_add must be VISIBLE in every workflow state (it is a benign,
    /// AutoRun, user-visible note — the ToolFilter arms are explicit name
    /// allow-lists, so forgetting an arm silently hides the tool from the
    /// model; this is the regression for review finding 1). Reviewing
    /// included since 2026-12-30 (reversal of the 2026-09-04 decision): a
    /// direct user request to queue an item must never be impossible
    /// mid-closing-sequence. Inside skills too since backlog 66c65db9: it
    /// rides the always-available set next to backlog_status/backlog_list,
    /// so a user queue request is never impossible mid-skill either (e.g.
    /// a run-all item invoking merge_to_main when the user steers to queue
    /// an item).
    #[test]
    fn backlog_add_visible_in_all_states() {
        let r = registry();
        let caps = Capabilities::openai();
        let visible = |f: ToolFilter| {
            r.schemas(&caps, &f)
                .into_iter()
                .any(|s| s.name == "backlog_add")
        };
        assert!(visible(ToolFilter::Planning), "visible in Planning");
        assert!(visible(ToolFilter::Executing), "visible in Executing");
        assert!(visible(ToolFilter::ExecutingResearch), "visible in ExecutingResearch");
        assert!(
            visible(ToolFilter::Reviewing),
            "visible in Reviewing (2026-12-30 reversal — user queue requests are never blocked mid-review)"
        );
        assert!(visible(ToolFilter::Complete), "visible in Complete");
        assert!(
            visible(ToolFilter::Skill(vec![])),
            "visible inside a skill (always-available set — backlog 66c65db9: a \
             user queue request must never be impossible mid-skill, e.g. a \
             run-all item invoking merge_to_main)"
        );
    }

    /// backlog_status must be VISIBLE in every workflow state AND inside
    /// skills (the user requirement: the tool is available in all states).
    /// Reviewing included since 2026-12-30 (reversal of the 2026-09-04
    /// decision): a direct user request to update an item's status must
    /// never be impossible mid-closing-sequence. backlog_status rides the
    /// always-available set next to ask_user / current_plan (and, since
    /// backlog 66c65db9, backlog_add too), so it stays visible even under
    /// an empty skill allow-list.
    #[test]
    fn backlog_status_visible_in_all_states_including_skills() {
        let r = registry();
        let caps = Capabilities::openai();
        let visible = |f: ToolFilter| {
            r.schemas(&caps, &f)
                .into_iter()
                .any(|s| s.name == "backlog_status")
        };
        assert!(visible(ToolFilter::Planning), "visible in Planning");
        assert!(visible(ToolFilter::Executing), "visible in Executing");
        assert!(visible(ToolFilter::ExecutingResearch), "visible in ExecutingResearch");
        assert!(
            visible(ToolFilter::Reviewing),
            "visible in Reviewing (2026-12-30 reversal — user status updates are never blocked mid-review)"
        );
        assert!(visible(ToolFilter::Complete), "visible in Complete");
        assert!(
            visible(ToolFilter::Skill(vec![])),
            "visible inside a skill (always-available set)"
        );
    }

    /// backlog_list is a READ-ONLY query, visible in every workflow state
    /// (like the two backlog mutation tools since the 2026-12-30 reversal
    /// of the 2026-09-04 decision) AND inside skills via the
    /// always-available set. A read-only reviewer gets it via its strict
    /// allow-list (REVIEWER_BASE_TOOLS names it).
    #[test]
    fn backlog_list_visible_in_all_states_and_skills() {
        let r = registry();
        let caps = Capabilities::openai();
        let visible = |f: ToolFilter| {
            r.schemas(&caps, &f)
                .into_iter()
                .any(|s| s.name == "backlog_list")
        };
        assert!(visible(ToolFilter::Planning), "visible in Planning");
        assert!(visible(ToolFilter::Executing), "visible in Executing");
        assert!(visible(ToolFilter::ExecutingResearch), "visible in ExecutingResearch");
        assert!(visible(ToolFilter::Reviewing), "visible in Reviewing");
        assert!(visible(ToolFilter::Complete), "visible in Complete");
        assert!(
            visible(ToolFilter::Skill(vec![])),
            "visible inside a skill (always-available set)"
        );
        // A reviewer sees it only when its strict allow-list names it.
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Reviewer(vec!["backlog_list".into()]))
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(names.contains(&"backlog_list".to_string()));
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Reviewer(vec![]))
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(!names.contains(&"backlog_list".to_string()));
    }

    /// load_tools is callable in every workflow state and inside skills
    /// (backlog 77efc1b7): the mcp.* reveal state gate is lifted — any
    /// state can reveal/list a group's tools, and the revealed tools stay
    /// filter-gated (mcp__ names stay excluded in Planning/Complete/
    /// research). Inside a skill the loader materializes named MCP tools
    /// (they don't exist in the registry until the group is revealed;
    /// named browser/image tools already bypass deferral via
    /// `explicitly_names`). A read-only reviewer never gets it (its strict
    /// allow-list would have to name it, and the base list never does).
    #[test]
    fn load_tools_allowed_in_every_state_and_inside_skills() {
        let allowed = |f: &ToolFilter| {
            f.allows(ToolCategory::Agent, SafetyLevel::AutoRun, "load_tools")
        };
        assert!(allowed(&ToolFilter::Planning), "allowed in Planning");
        assert!(allowed(&ToolFilter::Executing), "allowed in Executing");
        assert!(
            allowed(&ToolFilter::ExecutingResearch),
            "allowed in ExecutingResearch"
        );
        assert!(allowed(&ToolFilter::PlanFrozen), "allowed in PlanFrozen");
        assert!(allowed(&ToolFilter::Reviewing), "allowed in Reviewing");
        assert!(allowed(&ToolFilter::Complete), "allowed in Complete");
        assert!(
            allowed(&ToolFilter::Skill(vec![])),
            "allowed inside a skill (always-available set)"
        );
        assert!(
            allowed(&ToolFilter::Skill(vec![
                "offscreen_browser_navigate".into()
            ])),
            "allowed inside a skill that names deferred tools"
        );
        // A reviewer gets it only if its strict allow-list names it — the
        // read-only surface never auto-grants it.
        assert!(!allowed(&ToolFilter::Reviewer(vec![])));
    }

    /// The Skill filter is an allow-list: only the named tools (+ all memory
    /// tools, `ask_user`, `current_plan`, and the backlog tools) are
    /// visible, regardless of category or safety.
    #[test]
    fn skill_filter_is_an_allow_list() {
        let r = registry();
        let caps = Capabilities::openai();
        let filter = ToolFilter::Skill(vec!["file_read".into(), "skill_end".into()]);
        let names: Vec<String> = r
            .schemas(&caps, &filter)
            .into_iter()
            .map(|s| s.name)
            .collect();
        // Only the allow-listed tools + memory tools.
        assert!(names.contains(&"file_read".to_string()));
        assert!(names.contains(&"skill_end".to_string()));
        assert!(names.contains(&"memory_recall".to_string())); // always
                                                               // Everything else is hidden.
        assert!(!names.contains(&"file_write".to_string()));
        assert!(!names.contains(&"create_plan".to_string()));
        assert!(!names.contains(&"skill_start".to_string()));
    }

    /// HARD RULE: a review report can only be authored by a spawned reviewer.
    /// `write_review_report` is visible ONLY under the constructor-granted
    /// [`ToolFilter::Reviewer`] allow-list (and only when the list names it) —
    /// every base state (Planning/Executing/Reviewing/Complete) and every
    /// Skill allow-list denies it, so the main agent can never author a code
    /// review through the schema, and the dispatch-time re-check (which calls
    /// the same `allows`) denies a hallucinated call too. This is the
    /// regression guard for the reviewer-only authorship rule.
    #[test]
    fn write_review_report_visible_only_under_reviewer_filter() {
        let r = registry();
        let caps = Capabilities::openai();
        // Schema-level: never advertised outside the reviewer allow-list.
        for filter in [
            ToolFilter::Planning,
            ToolFilter::Executing,
            ToolFilter::Reviewing,
            ToolFilter::Complete,
            ToolFilter::Skill(vec!["write_review_report".into()]),
        ] {
            let names: Vec<String> = r
                .schemas(&caps, &filter)
                .into_iter()
                .map(|s| s.name)
                .collect();
            assert!(
                !names.contains(&"write_review_report".to_string()),
                "write_review_report must be hidden under {filter:?} — even a skill that lists it"
            );
        }
        // Dispatch-level: allows() denies it under every non-reviewer filter,
        // regardless of category/safety (a hallucinated call cannot run).
        assert!(!ToolFilter::Planning.allows(
            ToolCategory::Agent,
            SafetyLevel::AutoRun,
            "write_review_report"
        ));
        assert!(!ToolFilter::Executing.allows(
            ToolCategory::Agent,
            SafetyLevel::AutoRun,
            "write_review_report"
        ));
        assert!(!ToolFilter::Reviewing.allows(
            ToolCategory::Agent,
            SafetyLevel::AutoRun,
            "write_review_report"
        ));
        assert!(!ToolFilter::Complete.allows(
            ToolCategory::Agent,
            SafetyLevel::AutoRun,
            "write_review_report"
        ));
        assert!(
            !ToolFilter::Skill(vec!["write_review_report".into()]).allows(
                ToolCategory::Agent,
                SafetyLevel::AutoRun,
                "write_review_report"
            )
        );
        // A reviewer allow-list naming it grants it (the constructor path).
        assert!(
            ToolFilter::Reviewer(vec!["write_review_report".into()]).allows(
                ToolCategory::Agent,
                SafetyLevel::AutoRun,
                "write_review_report"
            )
        );
        // …and only when the reviewer list actually names it.
        assert!(!ToolFilter::Reviewer(vec!["file_read".into()]).allows(
            ToolCategory::Agent,
            SafetyLevel::AutoRun,
            "write_review_report"
        ));
    }

    /// The Reviewer filter is a STRICT allow-list: only the named tools +
    /// current_plan are visible — no auto-granted memory tools, no ask_user,
    /// no backlog tools, no plan tools, no finish. This is the enforcement
    /// point of the reviewer contract (query, never mutate).
    #[test]
    fn reviewer_filter_is_a_strict_allow_list() {
        let r = registry();
        let caps = Capabilities::openai();
        let filter = ToolFilter::Reviewer(vec!["file_read".into(), "memory_recall".into()]);
        let names: Vec<String> = r
            .schemas(&caps, &filter)
            .into_iter()
            .map(|s| s.name)
            .collect();
        // Allow-listed tools are visible (current_plan's admission is covered
        // by reviewer_filter_grants_nothing_implicitly via allows(); the
        // registry stub here has no current_plan tool registered).
        assert!(names.contains(&"file_read".to_string()));
        assert!(names.contains(&"memory_recall".to_string()));
        // Mutations of ANY kind are never visible, even though Skill auto-grants
        // some of them and the plan-reviewing state normally allows others.
        assert!(!names.contains(&"memory_write".to_string()));
        assert!(!names.contains(&"memory_delete".to_string()));
        assert!(!names.contains(&"ask_user".to_string()));
        assert!(!names.contains(&"backlog_status".to_string()));
        assert!(!names.contains(&"backlog_add".to_string()));
        assert!(!names.contains(&"create_plan".to_string()));
        assert!(!names.contains(&"update_plan".to_string()));
        assert!(!names.contains(&"complete_step".to_string()));
        assert!(!names.contains(&"abandon_plan".to_string()));
        assert!(!names.contains(&"finish".to_string()));
        assert!(!names.contains(&"spawn_agent".to_string()));
        assert!(!names.contains(&"file_write".to_string()));
        assert!(!names.contains(&"shell".to_string()));
        assert!(!names.contains(&"git".to_string()));
        assert!(!names.contains(&"skill_start".to_string()));
    }

    /// The Reviewer filter's strictness is independent of category: a memory
    /// tool is visible ONLY when explicitly allow-listed (unlike Skill, which
    /// auto-grants every memory tool), and ask_user/backlog_status — which
    /// Skill auto-grants (with current_plan and the other backlog tools)
    /// too — stay hidden even under an empty reviewer list.
    #[test]
    fn reviewer_filter_grants_nothing_implicitly() {
        let filter = ToolFilter::Reviewer(vec![]);
        // Memory tools are NOT auto-granted under Reviewer.
        assert!(!filter.allows(ToolCategory::Memory, SafetyLevel::AutoRun, "memory_recall"));
        assert!(!filter.allows(ToolCategory::Memory, SafetyLevel::AutoRun, "memory_write"));
        // The Skill auto-grant set stays hidden for a reviewer.
        assert!(!filter.allows(ToolCategory::Workflow, SafetyLevel::AutoRun, "ask_user"));
        assert!(!filter.allows(
            ToolCategory::Workflow,
            SafetyLevel::AutoRun,
            "backlog_status"
        ));
        // Only current_plan rides along (read-only orientation).
        assert!(filter.allows(ToolCategory::Workflow, SafetyLevel::AutoRun, "current_plan"));
        // An explicitly listed tool is visible regardless of category.
        let filter = ToolFilter::Reviewer(vec!["memory_recall".into()]);
        assert!(filter.allows(ToolCategory::Memory, SafetyLevel::AutoRun, "memory_recall"));
        assert!(!filter.allows(ToolCategory::Memory, SafetyLevel::AutoRun, "memory_list"));
    }

    /// schemas() must stop unconditionally including Memory tools: under
    /// Reviewer the schema set equals the allow-list, while every other arm
    /// (Skill included) still admits all memory tools — the regression guard
    /// for the memory-leak fix.
    #[test]
    fn schemas_reviewer_excludes_memory_mutations() {
        let r = registry();
        let caps = Capabilities::openai();
        let reviewer: Vec<String> = r
            .schemas(&caps, &ToolFilter::Reviewer(vec!["file_read".into()]))
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(reviewer.contains(&"file_read".to_string()));
        assert!(!reviewer.contains(&"memory_write".to_string()));
        assert!(!reviewer.contains(&"memory_recall".to_string()));
        // Regression: the base-state arms still include memory tools.
        let executing: Vec<String> = r
            .schemas(&caps, &ToolFilter::Executing)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(executing.contains(&"memory_write".to_string()));
        let skill: Vec<String> = r
            .schemas(&caps, &ToolFilter::Skill(vec![]))
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(skill.contains(&"memory_recall".to_string()));
    }

    #[test]
    fn strict_only_when_caps_allow() {
        // Plan 21118961: strict is scoped to the mutation/plan tools
        // (strict::STRICT_TOOLS) — flagged on strict-capable endpoints,
        // absent everywhere else. Read-only tools never carry the flag:
        // their schemas are not normalized, and an un-normalized schema
        // claiming strict is rejected by providers that enforce it.
        // (The normalization itself is unit-tested in provider::strict.)
        let r = registry();
        let caps_openai = Capabilities::openai();
        let caps_local = Capabilities::local();
        let openai_schemas = r.schemas(&caps_openai, &ToolFilter::Executing);
        let local_schemas = r.schemas(&caps_local, &ToolFilter::Executing);
        for s in &openai_schemas {
            if crate::provider::strict::wants_strict(&s.name) {
                assert_eq!(s.strict, Some(true), "{}", s.name);
            } else {
                assert!(s.strict.is_none(), "{}", s.name);
            }
        }
        // At least one listed tool is present under Executing, so the
        // Some(true) branch above is actually exercised.
        assert!(openai_schemas
            .iter()
            .any(|s| crate::provider::strict::wants_strict(&s.name)));
        assert!(local_schemas.iter().all(|s| s.strict.is_none()));
    }

    #[test]
    fn schemas_semantic_tools_first_then_stable() {
        // The tools array must be byte-stable across restarts for provider
        // prompt-cache prefix stability — but the cache law only needs
        // DETERMINISM, so the order is (priority class, name): the underused
        // semantic/knowledge tools (memory + code graph + search) sort first
        // for primacy at the tool-selection point, alphabetical within each
        // class.
        let r = registry();
        let caps = Capabilities::openai();
        let names: Vec<String> = r
            .schemas(&caps, &ToolFilter::Executing)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(
            names.len() > 1,
            "test is meaningful only with multiple tools"
        );
        // Deterministic: the Vec equals its own (class, name)-sorted clone.
        let mut expected = names.clone();
        expected.sort_by_key(|n| (priority_class(n), n.clone()));
        assert_eq!(names, expected, "schemas must be sorted by (class, name)");
        // The registry's memory tool (class 0) precedes every class-1 tool
        // even though it is not alphabetically first.
        let first_memory = names
            .iter()
            .position(|n| n.starts_with("memory_"))
            .expect("registry has a memory tool");
        let first_class1 = names
            .iter()
            .position(|n| priority_class(n) == 1)
            .expect("registry has class-1 tools");
        assert!(
            first_memory < first_class1,
            "semantic tools must sort before class-1 tools: {names:?}"
        );
        let first_class2 = names
            .iter()
            .position(|n| priority_class(n) == 2)
            .expect("registry has class-2 tools");
        assert!(
            first_class1 < first_class2,
            "class-1 base tools must sort before class-2 state-dependent tools: {names:?}"
        );
    }

    #[test]
    fn priority_class_covers_exactly_the_semantic_tools() {
        // Guard against a typo'd entry silently demoting a production tool to
        // class 1: pin the full class-0 set directly (the stub registry only
        // carries memory_recall, so the ordering test above can't catch a
        // misspelled graph_*/search* entry). Names verified against the real
        // registrations in codegraph.rs / memory/mod.rs / search.rs /
        // search_read.rs.
        const CLASS0: &[&str] = &[
            "graph_context",
            "graph_impact",
            "graph_path",
            "graph_search",
            "memory_consolidate",
            "memory_recall",
            "memory_write",
            "search",
            "search_read",
        ];
        for name in CLASS0 {
            assert_eq!(priority_class(name), 0, "{name} must be class 0");
        }
        assert_eq!(priority_class("read_files"), 1);
        assert_eq!(priority_class("ask_user"), 1);
        assert_eq!(priority_class("backlog_list"), 1);
        assert_eq!(priority_class("backlog_add"), 2, "state-dependent mutation tools are class 2");
        assert_eq!(priority_class("backlog_status"), 2);
        assert_eq!(priority_class("load_tools"), 2);
        assert_eq!(priority_class("shell"), 2);
        assert_eq!(priority_class("file_write"), 2);
        assert_eq!(priority_class("complete_step"), 2);
    }

    #[test]
    fn state_transition_preserves_class0_and_class1_prefix() {
        // The core motivation of 3-tier ordering: transitioning from Planning to
        // Executing to Reviewing only appends Class 2 mutation tools, leaving the
        // Class 0 + Class 1 prefix 100% byte-stable in the LLM tools array.
        let r = registry();
        let caps = Capabilities::openai();
        let planning_tools: Vec<String> = r
            .schemas(&caps, &ToolFilter::Planning)
            .into_iter()
            .filter(|s| priority_class(&s.name) < 2)
            .map(|s| s.name)
            .collect();
        let executing_tools: Vec<String> = r
            .schemas(&caps, &ToolFilter::Executing)
            .into_iter()
            .filter(|s| priority_class(&s.name) < 2)
            .map(|s| s.name)
            .collect();
        let reviewing_tools: Vec<String> = r
            .schemas(&caps, &ToolFilter::Reviewing)
            .into_iter()
            .filter(|s| priority_class(&s.name) < 2)
            .map(|s| s.name)
            .collect();
        assert_eq!(
            planning_tools, executing_tools,
            "Class 0 + Class 1 tools must be identical across Planning and Executing"
        );
        assert_eq!(
            executing_tools, reviewing_tools,
            "Class 0 + Class 1 tools must be identical across Executing and Reviewing"
        );
    }

    #[tokio::test]
    async fn dispatch_known_tool() {
        let r = registry();
        let call = ToolCall {
            id: "1".into(),
            name: "file_read".into(),
            arguments: serde_json::json!({}),
        };
        let result = r.dispatch(&call).await;
        assert!(result.success);
        assert_eq!(result.output, "contents");
    }

    #[tokio::test]
    async fn dispatch_unknown_tool() {
        let r = registry();
        let call = ToolCall {
            id: "1".into(),
            name: "nonexistent".into(),
            arguments: serde_json::json!({}),
        };
        let result = r.dispatch(&call).await;
        assert!(!result.success);
        assert!(result.output.contains("unknown tool"));
        assert!(result.output.contains("file_read")); // lists available
    }

    // Retired read-tool names must not dead-end: the unknown-tool error
    // carries the one-shot redirect naming the live tool + its arg shape
    // (backlog 6954f3e9 — models call `file_read`/`file_append` from
    // priors). `registry()` registers a "file_read" STUB, so the redirect
    // is probed on a fresh registry that only carries a live tool — both
    // legacy names are genuinely unknown to it.
    #[tokio::test]
    async fn dispatch_unknown_tool_legacy_names_redirect() {
        struct ProbeStub;
        #[async_trait]
        impl Tool for ProbeStub {
            fn name(&self) -> &str {
                "shell"
            }
            fn category(&self) -> ToolCategory {
                ToolCategory::Agent
            }
            fn schema(&self) -> ToolSchema {
                ToolSchema::new("shell", "probe stub", serde_json::json!({}))
            }
            fn safety(&self) -> SafetyLevel {
                SafetyLevel::NeedsApproval
            }
            async fn execute(&self, _args: Value) -> ToolResult {
                ToolResult::success("ran")
            }
        }
        let mut r = ToolRegistry::new();
        r.register(Box::new(ProbeStub));

        // file_read → read_files with the files-array arg shape.
        let call = ToolCall {
            id: "1".into(),
            name: "file_read".into(),
            arguments: serde_json::json!({}),
        };
        let result = r.dispatch(&call).await;
        assert!(!result.success);
        assert!(
            result.output.contains("unknown tool 'file_read'"),
            "the unknown-tool prefix stays: {}",
            result.output
        );
        assert!(
            result.output.contains("folded into read_files"),
            "the redirect names the live tool: {}",
            result.output
        );
        assert!(
            result.output.contains("files"),
            "the redirect carries the files-array shape: {}",
            result.output
        );

        // file_append → file_write with mode:"append".
        let call = ToolCall {
            id: "2".into(),
            name: "file_append".into(),
            arguments: serde_json::json!({}),
        };
        let result = r.dispatch(&call).await;
        assert!(!result.success);
        assert!(
            result.output.contains("unknown tool 'file_append'"),
            "the unknown-tool prefix stays: {}",
            result.output
        );
        assert!(
            result.output.contains("folded into file_write"),
            "the redirect names the live tool: {}",
            result.output
        );
        assert!(
            result.output.contains("mode"),
            "the redirect carries the mode/append shape: {}",
            result.output
        );
    }
}
