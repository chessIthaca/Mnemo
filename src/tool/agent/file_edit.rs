// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `file_edit` — string-replace edits with diff-based approval.
//!
//! Takes an old/new string pair, applies the replacement, and the approval
//! prompt renders a unified diff (via the `similar` crate) so you see exactly
//! what changes before approving. An ops array (`ops`) applies several edits
//! atomically — compact line ops (i/b/d/r verbs, ranges, payloads) and
//! anchor items in order, one write, one combined diff; any failing op
//! aborts with the file untouched.
//!
//! Byte-exactness (backlog 838b6f4e): `old_string` matches byte-exact —
//! JS-escaped apostrophes (`\'`), backslashes (`\\`), and line endings are
//! literal. On a miss, the escape-normalization fallbacks (unescaped/
//! escaped variants, whitespace normalization) absorb the apostrophe trap
//! and say so in a success NOTE; a genuine miss reports the first
//! difference. If the anchor contains a quote, a backslash, or is >3
//! lines, prefer line-range mode (`lines`).
//!
//! Hardening (backlog e8b39d72, completing 714196da's freshness contract):
//! every drift-class failure carries the fresh-read nudge
//! (`EDIT_STALE_READ_MARK`) and — per-agent — arms the gate that intercepts
//! the NEXT blind edit (any failure with zero reads is the contract, not
//! timeout-after-three). Emission-artifact validation rejects the observed
//! decay classes pre-write (markdown headings in code files, sentinel
//! whole-values, duplicated adjacent doc lines, a delimiter-balance
//! regression) with a re-emit/smaller-fragments message — deliberately not
//! the drift nudge. A growing ops-array balance names the offending op(s)
//! and the before → after deficit (backlog 08d2125d); `artifact_check: false`
//! is the explicit last-resort opt-out (verify with `cargo check` first).
//! Large payloads (~700+ chars) carry an advisory
//! emission-fragility NOTE on success.
//!
//! Batching (plan 892de584): a SECOND consecutive successful single-mode
//! edit to the same file carries one advisory NOTE pointing at one `ops`
//! batch for that file and one `multi_edit` across files. It fires once per
//! streak; an `ops` edit (already batched) or an edit to another path resets
//! the streak, and a failed edit neither counts nor resets it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::error::Result;
use crate::provider::{ApprovalPreview, ToolSchema};
use crate::tool::agent::edit_ops::{
    apply_ops, drift_error_with_excerpt, literal_splice, near_miss_diagnostic, parse_ops,
    validate_emission_artifacts, validate_op_items, with_fresh_read_nudge, EditOp, MatchOrigin,
    SpliceOutcome,
};
use crate::tool::agent::line_endings::{
    denormalize_literal_newlines, detect_line_ending, normalize_line_endings,
};
use crate::tool::agent::sandbox::Sandbox;
use crate::tool::{SafetyLevel, Tool, ToolCategory, ToolResult};

pub use crate::tool::agent::edit_ops::{compute_diff, EditItem};

/// Arguments for `file_edit`.
#[derive(Debug, Deserialize)]
pub struct FileEditArgs {
    pub path: String,
    /// The exact text to find (or a regex when `use_regex=true`). Required for
    /// string-matching mode; ignored when `lines` is set (line-range mode).
    /// Defaults to empty so line-range calls can omit it.
    #[serde(default, deserialize_with = "crate::tool::null_to_default")]
    pub old_string: String,
    /// The replacement text. Defaults to empty so multi-edit batch calls
    /// (`ops`) can omit it — the ops carry their own replacements. An
    /// empty `new_string` in single mode deletes `old_string`.
    #[serde(default, deserialize_with = "crate::tool::null_to_default")]
    pub new_string: String,
    #[serde(default, deserialize_with = "crate::tool::null_to_default")]
    pub replace_all: bool,
    /// Treat `old_string` as a Rust regular expression (default: false).
    /// Capture groups from the pattern can be referenced in `new_string`
    /// with `$1`, `$2`, … or `${name}` (regex-crate `Replacer` semantics).
    #[serde(default, deserialize_with = "crate::tool::null_to_default")]
    pub use_regex: bool,
    /// Replace at most N matches (vi-style `:s/…/…/` with a count). When
    /// `None`: `replace_all=false` replaces the first match only and
    /// `replace_all=true` replaces every match. When set, it takes precedence
    /// over `replace_all`.
    #[serde(default)]
    pub count: Option<usize>,
    /// Line-range edit mode (backlog 838b6f4e): `lines` is exactly
    /// `[start, end]` — 1-indexed, inclusive — and that range is replaced
    /// by `new_string`. No `old_string` matching is needed (an alternative
    /// to string matching that avoids whitespace-mismatch failures). One
    /// tuple parameter instead of a start/end pair: two independent
    /// optionals could be half-filled ("must both be set" — the observed
    /// failure class); a single array cannot. Mutually exclusive with
    /// `old_string`/`use_regex`/`replace_all`/`count`.
    #[serde(default)]
    pub lines: Option<Vec<usize>>,
    /// Read-receipt cite (backlog 3fdc605f, plan 5a21fc8f): the id a
    /// prior read_files call minted (the read section's `[read receipt …]`
    /// trailer). With `lines` it turns the line-range mode into a VALIDATED
    /// anchor — the current bytes at those lines must still match what the
    /// read served (any drift hard-fails with a fresh-read steer, never a
    /// fuzzy apply) — so the edit needs no `old_string` and the verbatim
    /// bytes never have to live in the model's context (compaction-proof).
    /// Mutually exclusive with every other field; requires `lines` +
    /// `new_string`.
    #[serde(default)]
    pub from_read: Option<String>,
    /// When true (literal mode only), locate `old_string` by normalizing
    /// whitespace — collapse runs of spaces/tabs to a single space and ignore
    /// trailing whitespace per line — so tab-vs-space or off-by-one-space
    /// mismatches still match. The replacement is spliced into the original
    /// content verbatim (surrounding whitespace preserved). Ignored in regex
    /// and line-range modes.
    #[serde(default, deserialize_with = "crate::tool::null_to_default")]
    pub fuzzy_whitespace: bool,
    /// Ops array (plan 2e27f896, extending the batch of plan be16ea36): the
    /// edits to apply IN ORDER — each element is either a compact line-op
    /// string or an anchor object `{old_string, new_string, count?,
    /// fuzzy_whitespace?}`. Compact ops: `{i|b|d|r}{N|N-M|N-}[:payload]`,
    /// 1-indexed inclusive — `i101:text` inserts after line 101 (`i0:` top,
    /// `i<line count>:` EOF), `b101:text` inserts before it, `d202-205`
    /// deletes (`d202` one line, `d100-` to EOF), `r102:text` replaces
    /// (`r100-120:text` a range; `r102:` leaves one empty line). Line numbers
    /// refer to the content as left by the preceding ops; an anchor must
    /// match exactly once unless it sets `count`. The result is written ONCE
    /// — any failing op aborts the whole array with NO write (the file stays
    /// byte-identical). Mutually exclusive with the single-edit fields: leave
    /// `old_string`/`new_string` empty and do not set `use_regex`/
    /// `replace_all`/`count`/`lines` (the array-level `fuzzy_whitespace` is
    /// each anchor's default). The legacy `edits` key is accepted as an alias.
    #[serde(default, alias = "edits")]
    pub ops: Option<Vec<serde_json::Value>>,
    /// Append mode (plan be16ea36 step 5): when true, `new_string` is added
    /// at EOF instead of replacing a match — no `old_string` is needed. The
    /// appended text starts on a fresh line (prefixed by the file's detected
    /// line ending when the file doesn't already end with one) and is
    /// re-emitted in the file's detected style; an empty file takes the
    /// caller's text verbatim (no style to preserve). Mutually exclusive
    /// with `ops`, line-range mode, `old_string`, and the matching knobs
    /// (`use_regex`/`replace_all`/`count`/`fuzzy_whitespace`). With an
    /// empty/omitted `new_string` it instead ENSURES the file ends with
    /// exactly one final newline: the detected line ending is added when
    /// missing; an already-terminated (or empty) file is returned
    /// unchanged with a note (backlog c19ec2ff). Errors when
    /// the file is missing — use `file_write` to create it.
    #[serde(default, deserialize_with = "crate::tool::null_to_default")]
    pub append: bool,
    /// Escape hatch (backlog 08d2125d): when explicitly `false`, skip the
    /// emission-artifact validation (the markdown-heading / sentinel /
    /// dup-doc-line / delimiter-balance classes) — the last resort for a
    /// legitimate edit the guard false-tripped. Verify the result yourself
    /// first (`cargo check`, `rustfmt --check <file>`); the call stays
    /// approval-gated as usual. Default: validate.
    #[serde(default)]
    pub artifact_check: Option<bool>,
}

/// Whether the emission-artifact validation runs for this call:
/// `artifact_check=false` is the explicit escape hatch (backlog 08d2125d).
fn artifact_checks_enabled(args: &FileEditArgs) -> bool {
    args.artifact_check != Some(false)
}

/// Plan 892de584 step 2: prefix of the advisory note that the SECOND
/// consecutive single-mode edit to the same file carries. Kept as a name so
/// tests — and any future display filter — can match it without the rest of
/// the sentence.
pub(crate) const SAME_FILE_STREAK_NOTE_PREFIX: &str = "NOTE: second single edit to ";

/// Consecutive successful single-mode edits to one path (plan 892de584 step
/// 2, D3): the batching nudge fires on the second edit of a streak and then
/// stays quiet until the streak breaks. An `ops`-mode edit (already batched)
/// or an edit to another path resets it; a failed edit leaves it untouched.
/// Per [`FileEditTool`] instance, never persisted.
#[derive(Default)]
struct EditStreak {
    /// The path of the current single-edit streak, if any.
    path: Option<PathBuf>,
    /// Consecutive successful single-mode edits to `path`.
    count: u32,
}

/// The `file_edit` tool.
pub struct FileEditTool {
    sandbox: Sandbox,
    /// The same-file single-edit streak for the batching nudge (plan 892de584
    /// step 2) — advisory state, per instance.
    edit_streak: Mutex<EditStreak>,
}

impl FileEditTool {
    /// Build the tool over a sandbox; the batching-nudge streak starts empty.
    pub fn new(sandbox: Sandbox) -> Self {
        Self {
            sandbox,
            edit_streak: Mutex::new(EditStreak::default()),
        }
    }

    /// Record one successful edit and return the batching note when this was
    /// the second consecutive single-mode edit to the same path (plan
    /// 892de584 step 2). Advisory only: the caller appends the note to the
    /// success output — the edit itself is never changed. `ops_mode` resets
    /// the streak (that call is already batched); `path` is the
    /// sandbox-validated path of the edit.
    fn note_same_file_streak(&self, path: Option<&Path>, ops_mode: bool) -> Option<String> {
        let mut streak = self
            .edit_streak
            .lock()
            .expect("file edit streak lock poisoned");
        if ops_mode {
            streak.path = None;
            streak.count = 0;
            return None;
        }
        // Only successful edits reach here and a success always has a
        // validated path; stay silent rather than guess if that ever changes.
        let path = path?;
        if streak.path.as_deref() == Some(path) {
            streak.count += 1;
        } else {
            streak.path = Some(path.to_path_buf());
            streak.count = 1;
        }
        (streak.count == 2).then(|| {
            format!(
                "{SAME_FILE_STREAK_NOTE_PREFIX}{} in a row — batch the remaining \
                 edits to this file into ONE file_edit call with `ops` (applied \
                 in order, one write), and edits across files into ONE \
                 multi_edit.",
                path.display()
            )
        })
    }
}

/// The result of preparing an edit (before applying): the diff + new content.
#[derive(Debug, Clone)]
pub struct PreparedEdit {
    pub path: String,
    pub diff: String,
    pub new_content: String,
    /// Success-output notes (backlog 838b6f4e C): match-origin fallback
    /// notes ("matched via escape-normalization") — `execute` appends them
    /// to the result output so a fallback is never silent; the approval
    /// path ignores them.
    pub notes: Vec<String>,
}

/// H5 advisory threshold (backlog e8b39d72): the payload size at which
/// emission decay was observed in the 2026-12-20 incident (~700+ chars of
/// dense tokenized source in a single edit). At or above this, the success
/// result carries a fragility NOTE — advisory only, never a rejection.
const EMISSION_FRAGILITY_PAYLOAD_BYTES: usize = 700;

/// H5 advisory (backlog e8b39d72): when the edit payload is at/above
/// [`EMISSION_FRAGILITY_PAYLOAD_BYTES`], the success result carries a NOTE
/// steering toward smaller fragments / `file_write` full-file replacement.
/// Advisory only — the edit still applies.
fn large_payload_note(args: &FileEditArgs) -> Option<String> {
    // Ops mode measures each element — the largest single emitted fragment
    // is what the advisory is about (anchor objects: their old/new pair;
    // compact line ops: the whole op string, payload included).
    if ops_present(args) {
        let ops = args.ops.as_deref().unwrap_or(&[]);
        let largest = ops
            .iter()
            .map(|value| match value {
                serde_json::Value::String(raw) => raw.len(),
                other => serde_json::from_value::<EditItem>(other.clone())
                    .map(|item| item.old_string.len().max(item.new_string.len()))
                    .unwrap_or(0),
            })
            .max()
            .unwrap_or(0);
        return (largest >= EMISSION_FRAGILITY_PAYLOAD_BYTES).then(|| {
            format!(
                "NOTE: large edit payload (largest op ~{largest} chars) — \
                 emission fragility has been observed near this size in long \
                 sessions; use smaller fragments, or file_write for a full-file \
                 replacement (backlog e8b39d72 H5)"
            )
        });
    }
    let (o, n) = (args.old_string.len(), args.new_string.len());
    let larger = o.max(n);
    (larger >= EMISSION_FRAGILITY_PAYLOAD_BYTES).then(|| {
        format!(
            "NOTE: large edit payload (old_string ~{o} chars, new_string ~{n} chars) — \
             emission fragility has been observed near this size in long sessions; \
             use smaller fragments, or file_write for a full-file replacement \
             (backlog e8b39d72 H5)"
        )
    })
}

/// Apply the edit to the file content, returning the new content + diff.
/// This does NOT write to disk — it's used to prepare the approval preview.
///
/// Dispatches to the multi-edit batch, line-range, regex, or literal
/// implementation depending on the args. The ops array (`ops`) takes
/// precedence (it is mutually exclusive with the single-edit fields);
/// line-range mode (`lines`) requires no `old_string`; otherwise the
/// `use_regex`/literal path runs.
pub fn prepare_edit(args: &FileEditArgs, content: &str) -> Result<PreparedEdit> {
    // No sandbox at this layer (the ~80 direct test callers): the display
    // path stands in for the validated one. A from_read cite resolves
    // against the receipt's sandbox-canonical path, so the tool paths
    // (execute + the approval preview) thread the real validated path
    // through prepare_edit_ctx. This layer still MINTS: every near-miss
    // literal miss mints its current-text excerpt receipt (plan f89fd63d
    // step 3) under the path it is handed — the display path here — so a
    // direct caller's excerpt receipt is citable only through the same
    // spelling.
    prepare_edit_ctx(args, content, "", Path::new(&args.path))
}

/// [`prepare_edit`] with the received-arguments truncation note threaded
/// in: the old_string-empty arm (the arg-shape rejection a truncated call
/// lands on when its edit payload was dropped in emission) appends it so
/// the rejection shows what the executor received (backlog 05a0905f). The
/// note is execute-only; every other caller (approval previews, tests)
/// passes "" and gets the historical text unchanged.
fn prepare_edit_ctx(
    args: &FileEditArgs,
    content: &str,
    received_note: &str,
    validated_path: &Path,
) -> Result<PreparedEdit> {
    if args.from_read.is_some() {
        // The read-receipt cite (backlog 3fdc605f) is the lines mode's
        // validated anchor — it combines with lines + new_string only.
        if ops_present(args) {
            return Err(crate::error::Error::InvalidInput(
                "from_read is mutually exclusive with ops — the anchor items carry \
                 their own from_read cites"
                    .into(),
            ));
        }
        if args.append {
            return Err(crate::error::Error::InvalidInput(
                "from_read is mutually exclusive with append".into(),
            ));
        }
        if args.lines.is_none() {
            return Err(crate::error::Error::InvalidInput(
                "from_read needs lines: [start, end] — it is the line-range mode's \
                 validated anchor (cite the receipt a read_files call minted)"
                    .into(),
            ));
        }
    }
    if ops_present(args) {
        prepare_edit_ops(args, content, validated_path)
    } else if args.append {
        prepare_edit_append(args, content)
    } else if args.lines.is_some() {
        prepare_edit_lines(args, content, validated_path)
    } else {
        // String-matching mode (literal or regex) requires a non-empty
        // old_string. An empty needle would insert new_string between every
        // character of the file (Rust's `str::replace` / `replacen` with an
        // empty pattern matches at every position) — silent corruption. The
        // line-range path above doesn't use old_string, so it's exempt.
        if args.old_string.is_empty() {
            // The {received_note} hole (backlog 05a0905f): "" keeps the
            // historical text byte-identical; execute threads the
            // received-bytes context + truncation remedy through so a
            // truncated call is never blind-retryable.
            return Err(crate::error::Error::InvalidInput(format!(
                "old_string is empty — provide old_string (string matching) or \
                 lines: [start, end] (line range). If you meant the literal text \
                 'null' (dropped by the null-stringify defense), use batch mode \
                 (an ops anchor item's old_string is required, never dropped) or \
                 use_regex (e.g. nul[l]){received_note}"
            )));
        }
        if args.use_regex {
            prepare_edit_regex(args, content)
        } else {
            prepare_edit_literal(args, content, validated_path)
        }
    }
}

/// Backlog c19ec2ff (b): `ops` counts as present only when `Some` AND
/// non-empty — a delivered `Some([])` means the caller populated the
/// single-edit fields and merely passed an empty array for the unused
/// parameter (hit twice mid-plan 2027-01-25); treating it as ops-mode
/// hard-errored with "ops is empty" instead of performing the obvious
/// single edit. All ops-mode branches use this predicate so an empty
/// array behaves exactly like an absent one everywhere.
fn ops_present(args: &FileEditArgs) -> bool {
    args.ops.as_deref().is_some_and(|v| !v.is_empty())
}

/// Line-range edit path: replace the `lines` range — `[start, end]`
/// (1-indexed, inclusive) — with `new_string`. No `old_string` matching is
/// needed — the caller identifies the region by line number (as shown by
/// `file_read`'s 1-indexed line prefixes), so whitespace/indentation
/// mismatch cannot cause a failure. The file's line-ending style is
/// preserved: `new_string` is normalized to the file's detected style
/// before insertion.
fn prepare_edit_lines(
    args: &FileEditArgs,
    content: &str,
    validated_path: &Path,
) -> Result<PreparedEdit> {
    // Exactly [start, end] (backlog 838b6f4e): one tuple parameter — the
    // half-filled start/end pair ("must both be set") is unrepresentable.
    let bounds = args.lines.as_deref().unwrap_or(&[]);
    if bounds.len() != 2 {
        return Err(crate::error::Error::InvalidInput(format!(
            "lines must be exactly [start, end] — got {} element(s). Expected \
             arguments: {{\"path\": \"<file>\", \"lines\": [<1-indexed N>, \
             <1-indexed M>], \"new_string\": \"<replacement>\"}} — or use string \
             mode (old_string + new_string) instead",
            bounds.len()
        )));
    }
    let (start, end) = (bounds[0], bounds[1]);

    // 1-indexed: start must be >= 1, and end >= start.
    if start == 0 {
        return Err(crate::error::Error::InvalidInput(
            "lines[0] (start) must be >= 1 (1-indexed)".into(),
        ));
    }
    if end < start {
        return Err(crate::error::Error::InvalidInput(format!(
            "lines[1] (end, {end}) must be >= lines[0] (start, {start})"
        )));
    }

    // The read-receipt cite (backlog 3fdc605f): the lines mode's
    // validated anchor. Exactly one anchor form per call, and the
    // CURRENT bytes at [start, end] must still match what the cited
    // read served — drift hard-fails with the fresh-read steering,
    // never a fuzzy apply. Without a cite the range stays blind (the
    // historical line-range semantics).
    //
    // A cite names lines in the READ's numbering, so the receipt's
    // recorded file-tool writes since that read are translated first
    // (plan f89fd63d step 2): `resolve` returns where those lines ARE
    // now, and that is the range this edit must splice.
    let (start, end) = match &args.from_read {
        Some(id) => {
            if !args.old_string.is_empty() {
                return Err(crate::error::Error::InvalidInput(
                    "from_read and old_string are BOTH set — exactly one anchor form: \
                     {old_string, new_string} (verbatim) or {from_read, lines, \
                     new_string} (read-receipt cite)"
                        .to_string(),
                ));
            }
            crate::tool::agent::read_registry::resolve(id, validated_path, start, end, content)?
        }
        None => (start, end),
    };

    // Split into lines. Rust's `str::lines()` splits on \n (dropping the
    // terminator) and does NOT yield a trailing empty element for a trailing
    // newline, so "a\nb\nc\n" → ["a","b","c"] (3 lines).
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Err(with_fresh_read_nudge("no lines to replace (file is empty)"));
    }

    // Convert to 0-indexed. Clamp end to the file's length so an over-large
    // end_line replaces through the last line rather than erroring (mirrors
    // how an editor behaves when you select past EOF).
    let start_idx = start - 1;
    let end_idx = (end - 1).min(lines.len() - 1);
    if start_idx >= lines.len() {
        return Err(with_fresh_read_nudge(format!(
            "lines[0] (start) {start} is past the end of the file ({} lines)",
            lines.len()
        )));
    }

    // Normalize new_string to the file's line-ending style so CRLF is preserved
    // (mirrors the literal path's handling).
    let le = detect_line_ending(content);
    let new_string = denormalize_literal_newlines(&normalize_line_endings(
        &args.new_string, le,
    ));

    // Rebuild as parts joined by the file's LE: the prefix lines, the
    // replacement (new_string, inserted verbatim), then the suffix lines.
    // This preserves multi-line new_string and the file's line-ending style.
    let mut parts: Vec<String> = Vec::with_capacity(lines.len() + 1);
    for line in &lines[..start_idx] {
        parts.push((*line).to_string());
    }
    parts.push(new_string.clone());
    for line in &lines[end_idx + 1..] {
        parts.push((*line).to_string());
    }
    let mut new_content = parts.join(le);

    // Preserve the original's trailing newline (if any). `lines()` drops the
    // terminator, so a file "a\nb\n" → ["a","b"] and join gives "a\nb" — we
    // re-append the trailing LE so the file's shape is preserved. CRLF files
    // end with '\n' too (the LF half of "\r\n"), so this check covers both.
    if content.ends_with('\n') {
        new_content.push_str(le);
    }

    if new_content == content {
        return Err(crate::error::Error::InvalidInput(
            "line-range edit produced no change (new_string equals the replaced lines)".into(),
        ));
    }

    if artifact_checks_enabled(args) {
        validate_emission_artifacts(&args.path, content, &new_string, &new_content)?;
    }
    let diff = compute_diff(&args.path, content, &new_content);
    Ok(PreparedEdit {
        path: args.path.clone(),
        diff,
        new_content,
        notes: Vec::new(),
    })
}

/// Literal (exact-string) edit path — EOL-agnostic matching (plan be16ea36
/// step 2): the file content AND the caller's `old_string` are normalized to
/// LF for matching, so a needle matches regardless of which ending style each
/// of its lines carries — a mixed-ending file whose needle spans both styles
/// no longer false-drifts on verified-identical text, and `replace_all`
/// reaches every occurrence instead of only detected-style ones. The
/// replacement is spliced into the ORIGINAL content at the mapped byte
/// offsets (untouched bytes keep their exact endings), with `new_string`
/// re-emitted in the file's detected (majority) ending style.
fn prepare_edit_literal(
    args: &FileEditArgs,
    content: &str,
    validated_path: &Path,
) -> Result<PreparedEdit> {
    let limit = if args.replace_all {
        usize::MAX
    } else {
        args.count.unwrap_or(1).max(1)
    };
    let SpliceOutcome {
        new_content,
        origin,
    } = match literal_splice(
        content,
        &args.old_string,
        &args.new_string,
        args.fuzzy_whitespace,
        limit,
    )? {
        Some(outcome) => outcome,
        None => {
            // First-difference pointer (backlog 838b6f4e D): append the
            // near-miss diagnostic so a retry can be corrected in one
            // shot. The drift nudge (and its steering marker) stays the
            // error's backbone — appended, never replaced.
            let base = if args.fuzzy_whitespace {
                "old_string not found in file (fuzzy_whitespace)"
            } else {
                "old_string not found in file"
            };
            let detail = near_miss_diagnostic(content, &args.old_string)
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            // Plan f89fd63d step 3: after the nudge's single line, hand back
            // the current text near the closest match with a fresh receipt,
            // so the corrected retry needs no full re-read. `content` is the
            // file's bytes (a miss writes nothing), which is what the
            // receipt's line hashes are checked against.
            return Err(drift_error_with_excerpt(
                format!("{base}{detail}"),
                validated_path,
                content,
                &args.old_string,
            ));
        }
    };

    if new_content == content {
        // Review L5: reachable with a VARIANT match whose replacement
        // equals the matched text (old=`it's`, new=`it\'s`, file=`it\'s`)
        // — the anchor WAS found; say so instead of "not found".
        let reason = if origin == MatchOrigin::Exact {
            "old_string not found in file"
        } else {
            "the anchor matched via a fallback variant but the edit produced \
             no change — old_string and new_string are equivalent for the \
             matched text"
        };
        return Err(crate::error::Error::NotFound(reason.into()));
    }
    // The spliced replacement, re-emitted in the file's detected style —
    // recomputed here for the emission validator (literal_splice owns the
    // splice; the validator wants the same replacement text).
    let le = detect_line_ending(content);
    let new_string = denormalize_literal_newlines(&normalize_line_endings(&args.new_string, le));
    if artifact_checks_enabled(args) {
        validate_emission_artifacts(&args.path, content, &new_string, &new_content)?;
    }
    let diff = compute_diff(&args.path, content, &new_content);
    let notes = origin
        .note()
        .map(|n| vec![n.to_string()])
        .unwrap_or_default();
    Ok(PreparedEdit {
        path: args.path.clone(),
        diff,
        new_content,
        notes,
    })
}

/// Ops path (plan 2e27f896; the batch of plan be16ea36 step 4): apply every
/// op — compact line ops and anchor objects alike — to the in-memory content
/// IN ORDER and return ONE PreparedEdit for the combined result. The caller
/// writes once, so any failing op aborts the whole array with the file
/// untouched on disk (atomicity). Line numbers refer to the content as left
/// by the preceding ops; each anchor must match exactly once unless it sets
/// `count` (which widens the match to the first N occurrences) — an
/// ambiguous anchor without a count is rejected, and every error names the
/// op's 1-based index. Emission artifacts are validated per op and once on
/// the combined brace delta (a legitimate two-step array can be temporarily
/// unbalanced mid-apply); the diff is one combined diff.
fn prepare_edit_ops(
    args: &FileEditArgs,
    content: &str,
    validated_path: &Path,
) -> Result<PreparedEdit> {
    let (ops, mut notes) = validate_ops(args)?;
    // The read-receipt cites resolve against the CURRENT bytes BEFORE any
    // op applies (backlog 3fdc605f): drift hard-fails with the fresh-read
    // steering and nothing is written.
    let ops = crate::tool::agent::edit_ops::resolve_read_anchors(validated_path, content, ops)?;
    let (new_content, apply_notes) = apply_ops(
        &args.path,
        content,
        &ops,
        args.fuzzy_whitespace,
        artifact_checks_enabled(args),
        validated_path,
    )?;
    notes.extend(apply_notes);
    let diff = compute_diff(&args.path, content, &new_content);
    Ok(PreparedEdit {
        path: args.path.clone(),
        diff,
        new_content,
        notes,
    })
}

/// Append mode (plan be16ea36 step 5): `new_string` is added at EOF — no
/// anchor matching. The appended text starts on a fresh line: when the file
/// has content and doesn't already end with a line ending, the file's
/// detected line ending is prefixed; a file that already ends with a line
/// ending (or is empty) gets no extra prefix, so no spurious blank line.
/// The appended text is re-emitted in the file's detected style (an empty
/// file takes the caller's text verbatim — there is no style to preserve,
/// matching `detect_line_ending_path`'s None convention). The caller must
/// have left `old_string` and the matching knobs unset (validated here);
/// execute() steers a missing file to `file_write`. An empty/omitted
/// `new_string` instead ENSURES the final newline: the detected line
/// ending is added when missing; an already-terminated (or empty) file
/// is returned unchanged with a note (backlog c19ec2ff).
fn prepare_edit_append(args: &FileEditArgs, content: &str) -> Result<PreparedEdit> {
    if ops_present(args) {
        return Err(crate::error::Error::InvalidInput(
            "append is mutually exclusive with ops".into(),
        ));
    }
    if args.lines.is_some() {
        return Err(crate::error::Error::InvalidInput(
            "append is mutually exclusive with line-range mode (lines)".into(),
        ));
    }
    if !args.old_string.is_empty() {
        return Err(crate::error::Error::InvalidInput(
            "append is mutually exclusive with old_string — there is nothing to \
             match in append mode"
                .into(),
        ));
    }
    if args.use_regex {
        return Err(crate::error::Error::InvalidInput(
            "append is mutually exclusive with use_regex — there is nothing to \
             match in append mode"
                .into(),
        ));
    }
    if args.replace_all {
        return Err(crate::error::Error::InvalidInput(
            "append is mutually exclusive with replace_all — there is nothing to \
             match in append mode"
                .into(),
        ));
    }
    if args.count.is_some() {
        return Err(crate::error::Error::InvalidInput(
            "append is mutually exclusive with count — there is nothing to match \
             in append mode"
                .into(),
        ));
    }
    if args.fuzzy_whitespace {
        return Err(crate::error::Error::InvalidInput(
            "append is mutually exclusive with fuzzy_whitespace — there is \
             nothing to match in append mode"
                .into(),
        ));
    }
    // Backlog c19ec2ff (a): an empty/omitted new_string is the
    // ensure-final-newline affordance — the one-call way to restore a
    // missing trailing EOF newline WITHOUT the newline byte having to
    // survive the delivered arguments (the 2027-01-25 restore attempts
    // failed because the trailing newline never arrived: the single-mode
    // no-op guard and the r-op payload-equals rejection both saw
    // newline-less strings, forcing a shell fallback).
    if args.new_string.is_empty() {
        let mut notes = Vec::new();
        let new_content = if content.is_empty() {
            notes.push("file is empty — there is no final newline to ensure".into());
            content.to_string()
        } else if content.ends_with('\n') {
            notes.push("file already ends with a newline — nothing to ensure".into());
            content.to_string()
        } else {
            notes.push("ensured final newline".into());
            format!("{content}{}", detect_line_ending(content))
        };
        let diff = compute_diff(&args.path, content, &new_content);
        return Ok(PreparedEdit {
            path: args.path.clone(),
            diff,
            new_content,
            notes,
        });
    }

    let le = detect_line_ending(content);
    let appended = if content.is_empty() {
        // Empty file: no style to preserve — write the caller's text
        // verbatim (consistent with detect_line_ending_path's None).
        args.new_string.clone()
    } else {
        let text = denormalize_literal_newlines(&normalize_line_endings(&args.new_string, le));
        // Start on a fresh line unless the file already ends with one
        // (both "\n" and "\r\n" end with '\n').
        if content.ends_with('\n') {
            text
        } else {
            format!("{le}{text}")
        }
    };
    let mut new_content = String::with_capacity(content.len() + appended.len());
    new_content.push_str(content);
    new_content.push_str(&appended);

    if artifact_checks_enabled(args) {
        validate_emission_artifacts(&args.path, content, &appended, &new_content)?;
    }
    let diff = compute_diff(&args.path, content, &new_content);
    Ok(PreparedEdit {
        path: args.path.clone(),
        diff,
        new_content,
        notes: Vec::new(),
    })
}

/// The ops mode's argument validation (plan 2e27f896, extending plan
/// be16ea36 step 4's batch validation): `ops` is mutually exclusive with
/// every single-edit field — the ops carry their own replacements — and must
/// be non-empty. The element forms and the anchor item-level checks are the
/// shared engine's (`edit_ops::parse_ops` / `edit_ops::validate_op_items`).
///
/// Placeholder tolerance (plan b583528b): workers on Ollama-hosted models
/// fill every schema key — a strict-mode endpoint's normalized schema puts
/// all of them in `required`, so the model cannot omit — emitting literal
/// filler (`"placeholder"`, whitespace) instead of null for the single-edit
/// keys it does not need. A top-level `old_string`/`new_string` pair that
/// cannot be a real single edit is ignored with a note in the result (so the
/// model learns); only a pair where BOTH halves look like a real edit stays
/// an error (genuinely ambiguous intent). Null-equivalent `count: 0` / an
/// empty `lines` array get the same treatment; `use_regex`/`replace_all`/
/// `append` true or a non-zero `count` / non-empty `lines` still signals
/// real single-edit intent and still rejects. Returns the parsed ops plus
/// the ignore notes.
fn validate_ops(args: &FileEditArgs) -> Result<(Vec<EditOp>, Vec<String>)> {
    let values = args
        .ops
        .as_deref()
        .ok_or_else(|| crate::error::Error::InvalidInput("ops is required".into()))?;
    if values.is_empty() {
        return Err(crate::error::Error::InvalidInput(
            "ops is empty — provide at least one op".into(),
        ));
    }
    // A top-level single-edit half "looks like a real edit" when it is
    // non-empty, non-whitespace, and not the literal placeholder filler
    // weak models emit for keys a strict endpoint's required list forced
    // them to fill (plan b583528b).
    let real_half = |s: &str| {
        let trimmed = s.trim();
        !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("placeholder")
    };
    if real_half(&args.old_string) && real_half(&args.new_string) {
        // Both halves look like a real single edit — the model may have
        // meant BOTH a single edit and a batch. Genuinely ambiguous.
        return Err(crate::error::Error::InvalidInput(
            "ops is mutually exclusive with old_string/new_string — the anchor \
             items carry their own edits. Both top-level fields look like a real \
             edit, so the intent is ambiguous: send the ops array ONLY (leave the \
             single-edit fields empty or null in ops mode), or drop ops and use \
             single-edit mode"
                .into(),
        ));
    }
    // The pair cannot be a real single edit (one half is empty,
    // whitespace-only, or placeholder filler): ignore whatever filler was
    // sent and note it, so the model learns instead of the call dying on a
    // field its endpoint's required list made it fill.
    let mut notes = Vec::new();
    let mut ignored: Vec<&str> = Vec::new();
    if !args.old_string.is_empty() {
        ignored.push("old_string");
    }
    if !args.new_string.is_empty() {
        ignored.push("new_string");
    }
    if args.use_regex {
        return Err(crate::error::Error::InvalidInput(
            "ops is mutually exclusive with use_regex — anchor items are literal \
             matches"
                .into(),
        ));
    }
    if args.replace_all {
        return Err(crate::error::Error::InvalidInput(
            "ops is mutually exclusive with replace_all — set count on the anchor \
             items instead"
                .into(),
        ));
    }
    match args.count {
        // Some(0) is null-equivalent filler ("replace at most 0 matches"
        // is never a real intent); a non-zero count is real intent.
        Some(0) => ignored.push("count"),
        Some(_) => {
            return Err(crate::error::Error::InvalidInput(
                "ops is mutually exclusive with count — set it on the anchor items \
                 instead"
                    .into(),
            ));
        }
        None => {}
    }
    match args.lines.as_deref() {
        // An empty array is null-equivalent filler; a non-empty one is a
        // real line-range intent.
        Some(&[]) => ignored.push("lines"),
        Some(_) => {
            return Err(crate::error::Error::InvalidInput(
                "ops is mutually exclusive with line-range mode (lines)".into(),
            ));
        }
        None => {}
    }
    if args.append {
        return Err(crate::error::Error::InvalidInput(
            "ops is mutually exclusive with append — an append has no anchors".into(),
        ));
    }
    if !ignored.is_empty() {
        notes.push(format!(
            "NOTE: ignored the top-level {} filler in ops mode — the ops array \
             carries every edit; leave the single-edit fields empty or null (never \
             placeholder) when using ops",
            ignored.join(", ")
        ));
    }
    let ops = parse_ops(values)?;
    validate_op_items(&ops)?;
    Ok((ops, notes))
}

/// Regex edit path: `old_string` is a Rust regex; `new_string` may reference
/// capture groups (`$1`, `${name}`). Line endings of the pattern and
/// replacement are normalized to the file's style so `\n` in a pattern still
/// matches CRLF files. When a multi-line pattern fails to match, the wrapper
/// retries once with the flipped ending (mixed-ending files, backlog #48).
fn prepare_edit_regex(args: &FileEditArgs, content: &str) -> Result<PreparedEdit> {
    let le = detect_line_ending(content);
    match prepare_edit_regex_with_le(args, content, le) {
        Err(crate::error::Error::NotFound(_)) if args.old_string.contains('\n') => {
            let alt = if le == "\n" { "\r\n" } else { "\n" };
            prepare_edit_regex_with_le(args, content, alt)
        }
        other => other,
    }
}

/// The regex edit body for ONE line-ending style `le`.
fn prepare_edit_regex_with_le(
    args: &FileEditArgs,
    content: &str,
    le: &str,
) -> Result<PreparedEdit> {
    let pattern = normalize_line_endings(&args.old_string, le);
    let replacement = denormalize_literal_newlines(&normalize_line_endings(
        &args.new_string, le,
    ));

    // Shared compile helper with allow_fallback=false: a mutation tool must
    // never silently change match semantics — a broken regex is a hard error
    // that points at literal mode instead (context names the offending
    // argument, review B2).
    let re = crate::tool::agent::pattern::compile_with_fallback(&pattern, false, false)
        .map_err(|e| crate::error::Error::InvalidInput(format!("in old_string: {e}")))?
        .regex;

    let limit = match args.count {
        Some(n) => n.max(1),
        None if args.replace_all => 0, // 0 = unlimited for `replacen`
        None => 1,
    };
    let new_content = re
        .replacen(content, limit, replacement.as_str())
        .into_owned();

    if new_content == content {
        return Err(with_fresh_read_nudge(
            "regex old_string matched nothing (or produced no change)",
        ));
    }
    if artifact_checks_enabled(args) {
        validate_emission_artifacts(&args.path, content, &replacement, &new_content)?;
    }
    let diff = compute_diff(&args.path, content, &new_content);
    Ok(PreparedEdit {
        path: args.path.clone(),
        diff,
        new_content,
        notes: Vec::new(),
    })
}

#[async_trait]
impl Tool for FileEditTool {
    fn name(&self) -> &str {
        "file_edit"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Agent
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "file_edit",
            "Replace old_string with new_string in a file; returns a unified \
             diff for approval. Read the file first (read_files): old_string \
             must match exactly, though escape and whitespace differences are \
             absorbed with a NOTE. JS-escaped apostrophes (\\'), backslashes \
             (\\\\) and line endings are literal. If the anchor contains a \
             quote or backslash, or spans more than 3 lines, prefer a compact \
             line op in ops. Modes: LITERAL (default, first occurrence; \
             replace_all or count=N widen a literal or regex match), REGEX \
             (use_regex), LINE-RANGE (lines: [start, end], no old_string; add \
             from_read to validate those lines against an earlier read), FUZZY \
             (fuzzy_whitespace, literal only), OPS (ops: applied in order with \
             one atomic write; a failing op leaves the file untouched) and \
             APPEND (append: new_string at EOF; the file must exist, use \
             file_write to create it). OPS and APPEND exclude every \
             single-edit field. An invalid regex is rejected with an error.",
            json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file, relative to the project root."},
                    "old_string": {"type": ["string", "null"], "description": "The exact text to find, or a regex when use_regex=true. Empty or null with ops."},
                    "new_string": {"type": ["string", "null"], "description": "The replacement text; $1/${name} capture refs work when use_regex=true. Required in single mode (empty deletes old_string); empty or null with ops. A replacement of exactly 'null' is read as empty, which deletes: use ops or include surrounding context."},
                    "replace_all": {"type": "boolean", "description": "Replace all occurrences (default: false)."},
                    "use_regex": {"type": "boolean", "description": "Treat old_string as a Rust regex (default: false). In new_string use real newlines: a literal backslash-n is inserted as-is."},
                    "count": {"type": "integer", "description": "Replace at most N matches (vi-style count); overrides replace_all."},
                    "lines": {"type": "array", "items": {"type": "integer"}, "description": "Line-range mode: exactly [start, end], 1-indexed inclusive, from read_files' line numbers. new_string replaces that range; old_string and the matching options are ignored."},
                    "fuzzy_whitespace": {"type": "boolean", "description": "Literal mode only: match old_string with runs of spaces/tabs collapsed and trailing whitespace ignored. The replacement is spliced in verbatim (default: false)."},
                    "from_read": {"type": "string", "description": "Read-receipt id from a read_files section trailer. With lines, those lines must still match what that read served, or the edit fails and asks for a fresh read. Needs no old_string and survives compaction. Requires lines + new_string; excludes every other field."},
                    "ops": {"type": "array", "description": "The edits, applied IN ORDER with one write; any \
                        failing op aborts the whole array and nothing is \
                        written. A compact line op is a string \
                        {i|b|d|r}{N|N-M|N-}[:payload], 1-indexed inclusive: \
                        'i101:text' inserts after line 101 ('i0:' top, 'i<line \
                        count>:' EOF), 'b101:text' inserts before it, \
                        'd202-205' deletes ('d202' one line, 'd100-' to EOF), \
                        'r102:text' replaces a line ('r100-120:text' a range; \
                        'r102:' leaves one empty line). To delete lines use a \
                        'd' op: a cite or line range with empty new_string \
                        leaves a blank line. Line numbers refer to the content \
                        as left by the preceding ops, except a read-receipt \
                        cite, whose lines use the cited read's numbering (a \
                        cite whose lines an earlier op changed is refused: \
                        split the edit and re-read). An element can also be an \
                        anchor {old_string, new_string, count?, \
                        fuzzy_whitespace?}, which must match exactly once \
                        unless it sets count, or a read-receipt cite \
                        {from_read, lines, new_string}. Excludes \
                        old_string/new_string/use_regex/replace_all/count/lines: \
                        leave those empty or null. An empty array counts as \
                        absent.", "items": {"anyOf": [{"type": "string"}, {"type": "object", "properties": {"old_string": {"type": "string", "description": "The exact text to find (EOL-agnostic matching)."}, "new_string": {"type": "string", "description": "The replacement text."}, "count": {"type": "integer", "description": "Max occurrences to replace (default 1)."}, "fuzzy_whitespace": {"type": "boolean", "description": "Whitespace-tolerant match (default: the array-level value)."}, "from_read": {"type": "string", "description": "Read-receipt id from a read_files trailer."}, "lines": {"type": "array", "items": {"type": "integer"}, "description": "The cite's [start, end], 1-indexed inclusive, in the cited read's numbering."}}, "required": ["new_string"]}]}},
                    "append": {"type": "boolean", "description": "Append mode: add new_string at EOF on a fresh line, no old_string needed. With an empty new_string it instead ensures the file ends with exactly one newline. Excludes ops, lines, old_string and the matching options. Errors when the file is missing: use file_write (default: false)."},
                    "artifact_check": {"type": "boolean", "description": "Last resort: false skips the emission-artifact validation (see the rejection message)."}
                },
                "required": ["path"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::NeedsApproval
    }

    fn approval_preview(&self, args: &serde_json::Value) -> Option<ApprovalPreview> {
        let args: FileEditArgs = serde_json::from_value(args.clone()).ok()?;
        self.prepare_for_approval(&args).ok()
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        // Backlog 05a0905f: the truncation note for the old_string-empty
        // rejection — captured while the raw arguments Value is still
        // alive (before it is shadowed by the parsed args; post-parse
        // the payload fields are gone, so this is the only place the
        // received bytes are visible).
        let received_note =
            crate::tool::error_message::received_truncation_note(&args);
        let args: FileEditArgs = match serde_json::from_value(args.clone()) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(crate::tool::error_message::sanitize_arguments_error_with(self.name(), &e, &args)),
        };
        // (backlog 1db26c95) Restore boundary-token markers to the raw
        // tokens in BOTH edit strings: the agent reconstructs old_string
        // from its escaped view of the file (without the restore it fails
        // to match the raw token on disk — the 2026-12-24 incident's
        // failed old_string match), and new_string must land the raw
        // token, not the marker. The request layer does the escaping (the
        // serving layer strips/maps the raw token from input). In regex
        // mode old_string is a PATTERN — the raw token's metacharacters
        // (the GLM token's `|` alternation) would silently change match
        // semantics — so its markers restore to a regex-QUOTED form; the
        // replacement (new_string) is not a pattern, plain restore
        // (review L4).
        let args = FileEditArgs {
            old_string: if args.use_regex {
                crate::provider::boundary::restore_boundary_tokens_regex_quoted(&args.old_string)
            } else {
                crate::provider::boundary::restore_boundary_tokens(&args.old_string)
            },
            new_string: crate::provider::boundary::restore_boundary_tokens(&args.new_string),
            ..args
        };

        // No-op guard (backlog 838b6f4e D): a single-mode LITERAL edit whose
        // old_string equals new_string replaces text with itself — reject it
        // BEFORE any file I/O with the exact message, instead of the generic
        // identical-strings error from deep inside the splice. Regex mode is
        // exempt (a pattern can equal its replacement text while still
        // changing the content); the normalized-equal guards (whitespace/
        // EOL) stay in the splice — only the byte-identical case is
        // knowable pre-read.
        if !ops_present(&args)
            && !args.append
            && args.lines.is_none()
            && !args.use_regex
            && !args.old_string.is_empty()
            && args.old_string == args.new_string
        {
            return ToolResult::error(
                "no-op edit: old_string equals new_string — nothing to change",
            );
        }

        // Offload the blocking validate + read + write onto the blocking pool
        // (Perf H1). The pure work (`prepare_edit`, `is_protected_write_target`)
        // runs inside the closure too because it consumes the content/validated
        // path produced there — keeping the exact error ordering (validate →
        // protected → read → prepare → write) identical to the pre-wrap path.
        let sandbox = self.sandbox.clone();
        // Batching-nudge streak key (plan 892de584 step 2): the
        // sandbox-validated path, computed before `args` moves into the
        // closure. A failed validation is `None` — the call fails too, so no
        // success is ever recorded against it.
        let streak_path = self.sandbox.validate(Path::new(&args.path)).ok();
        let ops_mode = ops_present(&args);
        let mut result = tokio::task::spawn_blocking(move || {
            let validated = match sandbox.validate(Path::new(&args.path)) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(format!("path validation failed: {e}")),
            };

            // Directory guard (backlog #89 sibling of file_read's): editing a
            // dir path must name the path kind, not surface the raw Windows
            // "Access is denied. (os error 5)" from read_to_string(dir).
            if validated.is_dir() {
                return ToolResult::error(format!(
                    "'{}' is a directory, not a file — read_files on '{}' returns its listing",
                    args.path, args.path
                ));
            }

            // Reject edits to protected paths (.coding state/bookkeeping or
            // the .git control plane) with the shared refusal message.
            // file_edit does NOT use the creation
            // ladder (it edits existing files — mkdir for a non-existent file
            // then read_to_string would fail confusingly).
            if let Err(e) = sandbox.refuse_if_protected(&validated) {
                return ToolResult::error(format!("{e}"));
            }

            let content = match std::fs::read_to_string(&validated) {
                Ok(c) => c,
                Err(e) if args.append && e.kind() == std::io::ErrorKind::NotFound => {
                    // Append mode requires an existing file — steer to
                    // file_write, which creates it (plan be16ea36 step 5).
                    return ToolResult::error(format!(
                        "cannot append: '{}' does not exist — use file_write \
                         (mode \"overwrite\") to create it first",
                        args.path
                    ));
                }
                Err(e) => return ToolResult::error(format!("failed to read '{}': {e}", args.path)),
            };

            let prepared = match prepare_edit_ctx(&args, &content, &received_note, &validated) {
                Ok(p) => p,
                Err(e) => return ToolResult::error(format!("{e}")),
            };

            // Write the new content.
            if let Err(e) = std::fs::write(&validated, &prepared.new_content) {
                return ToolResult::error(format!("failed to write '{}': {e}", args.path));
            }
            // The bytes are on disk — record the write against every read
            // receipt of this file, so a later from_read cite that still
            // names lines in its read's numbering is translated through it
            // (plan f89fd63d step 2).
            crate::tool::agent::read_registry::note_write(
                &validated,
                &content,
                &prepared.new_content,
            );

            // H5 advisory (backlog e8b39d72): a large payload gets a NOTE on
            // the success result — never a rejection.
            let mut output = format!("edited {}", args.path);
            if let Some(note) = large_payload_note(&args) {
                output.push('\n');
                output.push_str(&note);
            }
            for note in &prepared.notes {
                output.push('\n');
                output.push_str(note);
            }
            ToolResult {
                success: true,
                output,
                data: Some(json!({"diff": prepared.diff})),
            }
        })
        .await
        .unwrap_or_else(|e| ToolResult::error(format!("file edit task failed: {e}")));
        // The batching nudge (plan 892de584 step 2, D2): advice on the success
        // result at the moment of tool choice — advisory only, it never
        // changes the edit or the diff and never turns a success into an
        // error. A failed edit leaves the streak untouched.
        if result.success {
            if let Some(note) = self.note_same_file_streak(streak_path.as_deref(), ops_mode) {
                result.output.push('\n');
                result.output.push_str(&note);
            }
        }
        result
    }
}

/// Soft cap on approval-preview diff size (chars). Mirrors file_write (M3).
const PREVIEW_DIFF_CHAR_BUDGET: usize = 120_000;

impl FileEditTool {
    /// Prepare an edit for approval preview (without applying). Returns the
    /// diff and new content so the UI can show it before the user approves.
    /// Does not write to disk.
    pub fn prepare_for_approval(&self, args: &FileEditArgs) -> Result<ApprovalPreview> {
        let validated = self.sandbox.validate(Path::new(&args.path))?;
        // Same directory guard as execute — the preview path must fail with
        // the clear path-kind message, not a raw io error (backlog #89).
        if validated.is_dir() {
            return Err(crate::error::Error::Tool(format!(
                "'{}' is a directory, not a file — read_files on '{}' returns its listing",
                args.path, args.path
            )));
        }
        self.sandbox.refuse_if_protected(&validated)?;
        let content = std::fs::read_to_string(&validated)?;
        // Thread the validated path (backlog 3fdc605f): a from_read cite
        // must resolve its receipt in the preview too, exactly as execute
        // would.
        let prepared = prepare_edit_ctx(args, &content, "", &validated)?;
        let diff = if prepared.diff.chars().count() > PREVIEW_DIFF_CHAR_BUDGET {
            let mut d: String = prepared
                .diff
                .chars()
                .take(PREVIEW_DIFF_CHAR_BUDGET)
                .collect();
            d.push_str("\n… [preview truncated for size] …\n");
            d
        } else {
            prepared.diff
        };
        Ok(ApprovalPreview::Diff {
            path: validated,
            diff,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_tool(dir: &Path) -> FileEditTool {
        FileEditTool::new(Sandbox::new(dir).unwrap())
    }

    /// Plan 892de584 step 2: the SECOND consecutive single-mode edit to the
    /// same file carries one advisory note to batch; the first does not, and
    /// the note never changes the edit itself.
    #[tokio::test]
    async fn a_second_single_edit_to_the_same_file_notes_batching() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let tool = make_tool(dir.path());

        let first = tool
            .execute(json!({"path": "a.txt", "old_string": "one", "new_string": "two"}))
            .await;
        assert!(first.success, "{}", first.output);
        assert!(
            !first.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
            "the first edit must stay silent: {}",
            first.output
        );

        let second = tool
            .execute(json!({"path": "a.txt", "old_string": "two", "new_string": "three"}))
            .await;
        assert!(second.success, "{}", second.output);
        assert!(
            second.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
            "the second edit must carry the batching note: {}",
            second.output
        );
        // The note names both batch routes, and the edit still applied as sent.
        assert!(
            second.output.contains("multi_edit"),
            "the note names multi_edit: {}",
            second.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "three\n"
        );
    }

    /// Plan 892de584 step 2 (D4): the note fires once per streak — a third
    /// consecutive single edit to the same file stays silent.
    #[tokio::test]
    async fn the_batching_note_fires_once_per_streak() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let tool = make_tool(dir.path());

        for (step, (from, to)) in [("one", "two"), ("two", "three"), ("three", "four")]
            .into_iter()
            .enumerate()
        {
            let result = tool
                .execute(json!({"path": "a.txt", "old_string": from, "new_string": to}))
                .await;
            assert!(result.success, "{}", result.output);
            assert_eq!(
                result.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
                step == 1,
                "edit #{} of the streak: {}",
                step + 1,
                result.output
            );
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "four\n"
        );
    }

    /// Plan 892de584 step 2 (D3/D4): an edit to another file, and an
    /// ops-mode edit (already batched), both end the streak — the next single
    /// edit to the first file starts a fresh one and stays silent.
    #[tokio::test]
    async fn an_edit_to_another_file_or_an_ops_edit_resets_the_streak() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a1\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "b1\n").unwrap();
        let tool = make_tool(dir.path());

        // a.txt, b.txt, a.txt — the b.txt edit broke the streak.
        for (path, from, to) in [
            ("a.txt", "a1", "a2"),
            ("b.txt", "b1", "b2"),
            ("a.txt", "a2", "a3"),
        ] {
            let result = tool
                .execute(json!({"path": path, "old_string": from, "new_string": to}))
                .await;
            assert!(result.success, "{}", result.output);
            assert!(
                !result.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
                "{path} edit after a streak break must stay silent: {}",
                result.output
            );
        }

        // a.txt single (streak 1), a.txt via ops (already batched → resets),
        // a.txt single (streak 1 again, so silent).
        let ops = tool
            .execute(json!({"path": "a.txt", "ops": ["r1:a4"]}))
            .await;
        assert!(ops.success, "{}", ops.output);
        assert!(
            !ops.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
            "an ops edit is already batched: {}",
            ops.output
        );
        let again = tool
            .execute(json!({"path": "a.txt", "old_string": "a4", "new_string": "a5"}))
            .await;
        assert!(again.success, "{}", again.output);
        assert!(
            !again.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
            "the ops edit reset the streak: {}",
            again.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a5\n"
        );
    }

    /// Plan 892de584 step 2: a failed edit neither counts nor ends the streak
    /// — the next successful edit is still the SECOND of the streak.
    #[tokio::test]
    async fn a_failed_edit_does_not_count_toward_the_streak() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let tool = make_tool(dir.path());

        let first = tool
            .execute(json!({"path": "a.txt", "old_string": "one", "new_string": "two"}))
            .await;
        assert!(first.success, "{}", first.output);

        let failed = tool
            .execute(json!({"path": "a.txt", "old_string": "no such line", "new_string": "x"}))
            .await;
        assert!(!failed.success, "{}", failed.output);
        assert!(
            !failed.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
            "a failure never carries the note: {}",
            failed.output
        );

        let after = tool
            .execute(json!({"path": "a.txt", "old_string": "two", "new_string": "three"}))
            .await;
        assert!(after.success, "{}", after.output);
        assert!(
            after.output.contains(SAME_FILE_STREAK_NOTE_PREFIX),
            "the failure neither counted nor reset the streak: {}",
            after.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "three\n"
        );
    }

    #[test]
    fn strict_mode_shape_all_keys_null_optionals_deserializes() {
        // Plan 21118961 regression (review HIGH 1): strict mode forces
        // EVERY schema key present, with `null` as the sanctioned "no
        // value" for the optional ones. The non-Option optional fields
        // must accept null (null_to_default), not just absence —
        // line-range mode (old_string/new_string null) and batch mode
        // are the advertised primary paths that would otherwise break.
        let args: FileEditArgs = serde_json::from_value(serde_json::json!({
            "path": "a.txt",
            "old_string": null,
            "new_string": null,
            "replace_all": null,
            "use_regex": null,
            "fuzzy_whitespace": null,
            "count": null,
            "lines": [1, 2],
            "ops": null,
            "append": null
        }))
        .expect("the strict-mode shape must deserialize");
        assert_eq!(args.path, "a.txt");
        assert_eq!(args.old_string, "");
        assert_eq!(args.new_string, "");
        assert!(!args.replace_all);
        assert!(!args.use_regex);
        assert!(!args.fuzzy_whitespace);
        assert!(!args.append);
        assert_eq!(args.count, None);
        assert!(args.ops.is_none());
        assert_eq!(args.lines, Some(vec![1, 2]));
    }

    #[tokio::test]
    async fn old_string_empty_rejection_carries_received_bytes_context() {
        // Backlog 05a0905f regression (plan 81a1b70d): a truncated
        // file_edit payload whose old_string/new_string were dropped in
        // emission used to reject with only "old_string is empty — …",
        // never showing that the executor received just the path — the
        // model blind-retried the identical payload. The rejection must
        // carry the received byte count + keys + the truncation remedy.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\n").unwrap();
        let result = tool.execute(serde_json::json!({"path": "a.txt"})).await;
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("old_string is empty"),
            "{}",
            result.output
        );
        assert!(result.output.contains("received"), "{}", result.output);
        assert!(result.output.contains("bytes"), "{}", result.output);
        assert!(result.output.contains("re-emit"), "{}", result.output);
    }

    /// Read `path` via the read tool and return the receipt id it minted
    /// (backlog 3fdc605f, plan 5a21fc8f): the from_read cite form needs
    /// the id, not the verbatim bytes — the whole point of the reference
    /// anchor.
    async fn mint_receipt(dir: &Path, path: &str) -> String {
        let read = crate::tool::agent::read_files::ReadFilesTool::new(Sandbox::new(dir).unwrap());
        let result = read
            .execute(serde_json::json!({"files": [{"path": path}]}))
            .await;
        assert!(result.success, "{}", result.output);
        result
            .output
            .lines()
            .find(|l| l.contains("[read receipt "))
            .and_then(|l| l.split("[read receipt ").nth(1))
            .and_then(|rest| rest.split([' ', ']']).next())
            .unwrap_or_else(|| panic!("read must mint a receipt: {}", result.output))
            .to_string()
    }

    #[tokio::test]
    async fn from_read_anchor_applies_cleanly_on_unchanged_file() {
        // Backlog 3fdc605f acceptance (1): an edit whose anchor is a
        // line-range reference to a prior read applies cleanly while the
        // file is unchanged — the verbatim old_string never needs to
        // live in the model's context.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [2, 2], "new_string": "B"
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nB\nc\n"
        );
    }

    /// The receipt id and line span a miss's current-text excerpt advertises
    /// (plan f89fd63d step 3), so a test can cite exactly what it served.
    fn excerpt_header(output: &str) -> (String, usize, usize) {
        let header = output
            .lines()
            .find(|l| l.starts_with(crate::tool::agent::edit_ops::NEAR_MISS_EXCERPT_MARK))
            .unwrap_or_else(|| panic!("the miss serves an excerpt: {output}"));
        let id = header
            .split("read receipt ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or_else(|| panic!("the header names a receipt: {header}"))
            .to_string();
        let range = header
            .split("(lines ")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .unwrap_or_else(|| panic!("the header names a range: {header}"));
        let (start, end) = range.split_once('-').expect("a start-end span");
        (id, start.parse().unwrap(), end.parse().unwrap())
    }

    #[tokio::test]
    async fn first_error_line_unchanged_with_excerpt() {
        // Plan f89fd63d step 3: the current-text excerpt is APPENDED after
        // the drift nudge — after its single line, which carries the
        // EditStaleRead steering marker. The first line must stay
        // byte-identical, or marker detection and the gate stop seeing the
        // drift class.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(
            dir.path().join("a.txt"),
            "alpha line\nbeta line\ngamma line\n",
        )
        .unwrap();
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "old_string": "alpha line\nbeta LINE\ngamma line",
                "new_string": "x"
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        let mut lines = result.output.lines();
        let first = lines.next().unwrap();
        assert!(
            first
                .starts_with("not found: old_string not found in file — near-miss: matched "),
            "{first}"
        );
        assert!(
            first.ends_with(&format!(
                "{} (read_files, this exact path) and retry with the exact current text; \
                 do not edit without a fresh read.",
                crate::agent::steering_stats::EDIT_STALE_READ_MARK
            )),
            "the marker line is unchanged: {first}"
        );
        assert!(
            !first.contains(crate::tool::agent::edit_ops::NEAR_MISS_EXCERPT_MARK),
            "the excerpt never shares the marker line: {first}"
        );
        assert!(
            lines
                .next()
                .unwrap()
                .starts_with(crate::tool::agent::edit_ops::NEAR_MISS_EXCERPT_MARK),
            "the excerpt follows on the next line"
        );
        // The drift marker still fires on the shipped first line.
        assert!(
            crate::agent::steering_stats::is_edit_drift_failure("file_edit", &result.output),
            "{}",
            result.output
        );
        // Nothing was written.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "alpha line\nbeta line\ngamma line\n"
        );
    }

    #[tokio::test]
    async fn excerpt_receipt_cite_applies_without_reread() {
        // Plan f89fd63d step 3 acceptance: a misremembered old_string is
        // fixed in ONE retry. The miss serves the current text with a fresh
        // receipt; citing exactly those lines applies with no read_files
        // call in between.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(
            dir.path().join("a.txt"),
            "alpha line\nbeta line\ngamma line\ndelta line\n",
        )
        .unwrap();
        let miss = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "old_string": "alpha line\nbeta LINE\ngamma line",
                "new_string": "alpha line\nbeta line\nGAMMA line"
            }))
            .await;
        assert!(!miss.success, "{}", miss.output);
        let (id, start, end) = excerpt_header(&miss.output);
        assert_eq!((start, end), (1, 4), "the window covers the served lines");
        let cite = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [start, end], "new_string": "FIXED"
            }))
            .await;
        assert!(
            cite.success,
            "the excerpt's receipt applies without a re-read: {}",
            cite.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "FIXED\n"
        );
    }

    #[tokio::test]
    async fn from_read_anchor_hard_fails_on_drift_never_fuzzy() {
        // Backlog 3fdc605f acceptance (2): when the file changed since the
        // read, the reference anchor HARD-FAILS with the fresh-read
        // steering — never a blind/fuzzy apply of stale line numbers.
        // Pre-fix red: the unknown from_read key was silently ignored and
        // the blind lines-mode replace applied anyway.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        std::fs::write(dir.path().join("a.txt"), "a\nZZ\nc\n").unwrap();
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [2, 2], "new_string": "B"
            }))
            .await;
        assert!(!result.success, "drift must hard-fail: {}", result.output);
        assert!(
            result
                .output
                .contains(crate::agent::steering_stats::EDIT_STALE_READ_MARK),
            "the drift rejection carries the fresh-read steering: {}",
            result.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nZZ\nc\n",
            "never a fuzzy apply: the file keeps the drifted content"
        );
    }

    #[tokio::test]
    async fn from_read_unknown_id_steers_to_a_fresh_read() {
        // An unknown receipt id is rejected with the id named and a
        // steering to re-read — never silently ignored. Pre-fix red: the
        // unknown key fell through to the BLIND lines-mode replace and
        // the edit applied anyway.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": "r404", "lines": [2, 2], "new_string": "B"
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("r404"),
            "the unknown id must be named: {}",
            result.output
        );
        assert!(
            result
                .output
                .contains(crate::agent::steering_stats::EDIT_STALE_READ_MARK),
            "steering to a fresh read: {}",
            result.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nb\nc\n"
        );
    }

    #[tokio::test]
    async fn from_read_rejects_both_forms_set() {
        // Shape rule: exactly one of old_string | from_read+lines — both
        // set is ambiguous. Pre-fix red: lines mode won and old_string
        // was silently ignored.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "from_read": "rwhatever",
                "lines": [2, 2],
                "old_string": "b",
                "new_string": "B"
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("from_read") && result.output.contains("old_string"),
            "the shape error names both forms: {}",
            result.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nb\nc\n"
        );
    }

    #[tokio::test]
    async fn from_read_resumes_a_sequence_without_rereading() {
        // Backlog 3fdc605f acceptance (3): one read serves a whole
        // interrupted edit sequence — two sequential edits cite the SAME
        // receipt at disjoint ranges with no re-read between them (the
        // post-compaction resume: the bytes are gone from context, the
        // id is not). Validation is per-line (the receipt's line
        // hashes), not whole-file: edit 1 touching line 2 must not
        // invalidate the line-5 anchor.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\nd\ne\n").unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        let first = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [2, 2], "new_string": "B"
            }))
            .await;
        assert!(first.success, "{}", first.output);
        // No re-read: the same receipt, a disjoint range.
        let second = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [5, 5], "new_string": "E"
            }))
            .await;
        assert!(second.success, "{}", second.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nB\nc\nd\nE\n"
        );
    }

    #[tokio::test]
    async fn cite_after_own_edit_above_resolves_in_read_coordinates() {
        // Plan f89fd63d step 2 regression (evidence: simFactories01
        // messages 199 -> 201, 211 -> 213): a worker read a file, edited
        // lines 80-96 (growing them by 20 lines), then cited the SAME
        // receipt at lines 180-190. The receipt's hashes were still valid —
        // the edit sat entirely above the cited range — but the cite's
        // numbers no longer matched the file's, so the edit was refused
        // with "line 180 changed since read" and the worker burned a turn
        // on a full re-read. The registry now translates a cite through
        // every file-tool write to its path, so the cite lands on the lines
        // the read served.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let original: String = (1..=300).map(|n| format!("l{n}\n")).collect();
        std::fs::write(dir.path().join("a.txt"), &original).unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        // Own edit ABOVE the cite: lines 80-96 (17 lines) become 37 lines,
        // so every line below moves down by 20.
        let grown: Vec<String> = (1..=37).map(|n| format!("x{n}")).collect();
        let first = tool
            .execute(serde_json::json!({
                "path": "a.txt", "lines": [80, 96], "new_string": grown.join("\n")
            }))
            .await;
        assert!(first.success, "{}", first.output);
        // No re-read: the same receipt, cited in ITS OWN numbering. The
        // lines it served as 180-190 now sit at 200-210.
        let second = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [180, 190],
                "new_string": "REPLACED"
            }))
            .await;
        assert!(
            second.success,
            "a cite above an own edit must resolve in read coordinates: {}",
            second.output
        );
        let after = std::fs::read_to_string(dir.path().join("a.txt")).unwrap();
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(lines.len(), 310, "300 lines + 20 inserted - 11 + 1");
        assert_eq!(lines[0], "l1", "the edit above left lines 1-79 alone");
        assert_eq!(lines[79], "x1");
        assert_eq!(lines[198], "l179");
        assert_eq!(
            lines[199], "REPLACED",
            "the line the read served as line 180"
        );
        assert_eq!(lines[200], "l191");
    }

    #[tokio::test]
    async fn cite_into_rewritten_region_is_refused_with_drift_nudge() {
        // A cite whose lines an earlier FILE-TOOL write rewrote can never
        // apply: those bytes are gone from the file, so no translation lands
        // on them — drift class, and the nudge names the read and the
        // rewritten range (plan f89fd63d step 2).
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        let first = tool
            .execute(serde_json::json!({
                "path": "a.txt", "lines": [2, 3], "new_string": "B\nC"
            }))
            .await;
        assert!(first.success, "{}", first.output);
        let second = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [3, 3], "new_string": "X"
            }))
            .await;
        assert!(
            !second.success,
            "a rewritten cite must fail: {}",
            second.output
        );
        assert!(
            second
                .output
                .contains(crate::agent::steering_stats::EDIT_STALE_READ_MARK),
            "drift class carries the fresh-read steering: {}",
            second.output
        );
        assert!(
            second
                .output
                .contains("were rewritten by an edit since that read"),
            "{}",
            second.output
        );
        assert!(
            second.output.contains("lines 2-3 at the time"),
            "the rewritten range is named: {}",
            second.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "l1\nB\nC\nl4\nl5\n"
        );
    }

    #[tokio::test]
    async fn crlf_preserving_edit_does_not_count_as_full_rewrite() {
        // A CRLF-preserving write must not look like a whole-file rewrite:
        // the shift is computed on EOL-agnostic lines, so it covers only
        // what actually changed and a cite ABOVE it still resolves.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\r\nb\r\nc\r\nd\r\n").unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        let first = tool
            .execute(serde_json::json!({
                "path": "a.txt", "lines": [3, 3], "new_string": "C"
            }))
            .await;
        assert!(first.success, "{}", first.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\r\nb\r\nC\r\nd\r\n"
        );
        let second = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [1, 2], "new_string": "A\nB"
            }))
            .await;
        assert!(second.success, "{}", second.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "A\r\nB\r\nC\r\nd\r\n",
            "the file keeps its CRLF style throughout"
        );
    }

    #[tokio::test]
    async fn shell_rewrite_still_fails_hash_check() {
        // Only FILE-TOOL writes are recorded. A shell command (or a format
        // run) rewrites the file behind the registry's back, so a cite over
        // the changed lines still fails its hash check — today's behavior,
        // unchanged by the shift bookkeeping.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        std::fs::write(dir.path().join("a.txt"), "a\nZZ\nc\n").unwrap();
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt", "from_read": id, "lines": [2, 2], "new_string": "B"
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("line 2 changed since read"),
            "{}",
            result.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nZZ\nc\n"
        );
    }

    #[tokio::test]
    async fn from_read_cite_after_an_insert_lands_on_the_cited_lines() {
        // Plan f302cc0e regression (bug 2026-11-02): a batched ops array
        // whose earlier ops shift line numbers applied a from_read cite at
        // its raw cited numbers against the RUNNING content — the
        // replacement landed three lines too high and silently corrupted
        // the file (store.ts et al., worker memoryPaths122 on
        // deepseek-flash). The cite's range arrives in PRE-CALL coordinates
        // — the read's numbering translated through every file-tool write
        // recorded since that read, i.e. the file as it is BEFORE any op in
        // this array applies — and must land on exactly those lines however
        // many ops precede it in the array.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(
            dir.path().join("a.txt"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
        )
        .unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        // Op 1 inserts three lines after line 2 (compact-op coordinates:
        // the content as op 1 leaves it). The cite then names lines 8-9 of
        // the READ — 'eight'/'nine', running lines 11-12 after the insert.
        // Pre-fix red: the cite replaced running lines 8-9 ('six'/'seven')
        // instead, with every check passing.
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "ops": [
                    "i2:INS1\nINS2\nINS3",
                    {"from_read": id, "lines": [8, 9], "new_string": "REPLACED"}
                ]
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\ntwo\nINS1\nINS2\nINS3\nthree\nfour\nfive\nsix\nseven\nREPLACED\nten\n",
            "exactly the cited lines replaced, nothing else"
        );
    }

    #[tokio::test]
    async fn from_read_cite_with_explicit_null_fields_applies() {
        // The advertised schema lists every item field as required and
        // nullable, so a schema-following model sends `"old_string": null`
        // on a cite. Null means absent here, not a type error: the DeepSeek
        // trial of the shortened tool text hit this on 3 of 9 cites in ops.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "ops": [{
                    "old_string": null,
                    "from_read": id,
                    "lines": [2, 2],
                    "new_string": "TWO",
                    "count": null,
                    "fuzzy_whitespace": null
                }]
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\nTWO\nthree\n"
        );
    }

    #[tokio::test]
    async fn anchor_with_null_old_string_and_no_cite_is_refused() {
        // Accepting null must not turn a nameless anchor into an edit: with
        // no `from_read` there is nothing to locate, so the file stays as is.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "ops": [{"old_string": null, "new_string": "X"}]
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\ntwo\n"
        );
    }

    #[tokio::test]
    async fn from_read_two_disjoint_cites_with_a_deletion_between_them() {
        // Plan f302cc0e acceptance: several disjoint cites of ONE receipt in
        // ONE array all land on their cited lines, across a deletion that
        // shifts the later cite. Pre-fix red: the second cite replaced the
        // lines the deletion had slid into its raw numbers.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        std::fs::write(
            dir.path().join("a.txt"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
        )
        .unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        let result = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "ops": [
                    {"from_read": id, "lines": [8, 9], "new_string": "EIGHT-NINE"},
                    "d1",
                    {"from_read": id, "lines": [3, 4], "new_string": "THREE-FOUR"}
                ]
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "two\nTHREE-FOUR\nfive\nsix\nseven\nEIGHT-NINE\nten\n"
        );
    }

    #[tokio::test]
    async fn from_read_cite_overlapping_an_earlier_op_is_refused_atomically() {
        // Plan f302cc0e: a cite whose cited lines an earlier op in the SAME
        // array already changed cannot be applied — the contiguous block it
        // validated no longer exists. The whole call is refused (nothing
        // written, the earlier op's change discarded too) with a steer to
        // split the edit and re-read. Pre-fix: the blind apply silently
        // replaced whatever had slid into those line numbers.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let original = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
        std::fs::write(dir.path().join("a.txt"), original).unwrap();
        let id = mint_receipt(dir.path(), "a.txt").await;
        // Case 1: an earlier op REPLACED a line inside the cited range.
        let replaced = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "ops": [
                    "r5:FIVE!",
                    {"from_read": id, "lines": [4, 6], "new_string": "REPLACED"}
                ]
            }))
            .await;
        assert!(!replaced.success, "overlap must refuse: {}", replaced.output);
        assert!(
            replaced.output.contains("read-receipt cite")
                && replaced.output.contains("[4, 6]"),
            "the refusal names the cite and its range: {}",
            replaced.output
        );
        assert!(
            replaced.output.contains("Split the edit")
                && replaced.output.contains("re-read the file"),
            "the refusal steers to split the edit and re-read: {}",
            replaced.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            original,
            "atomic: the earlier op's change is not written either"
        );
        // Case 2: an earlier op INSERTED a line strictly inside the range —
        // no cited line was modified, but the contiguous block is gone.
        let inserted = tool
            .execute(serde_json::json!({
                "path": "a.txt",
                "ops": [
                    "i4:NEW",
                    {"from_read": id, "lines": [4, 6], "new_string": "REPLACED"}
                ]
            }))
            .await;
        assert!(!inserted.success, "overlap must refuse: {}", inserted.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            original,
            "atomic: still untouched"
        );
    }

    /// Build literal-mode args (the common case for existing tests).
    fn lit_args(path: &str, old: &str, new: &str, replace_all: bool) -> FileEditArgs {
        FileEditArgs {
            from_read: None,
            path: path.into(),
            old_string: old.into(),
            new_string: new.into(),
            replace_all,
            use_regex: false,
            count: None,
            lines: None,
            fuzzy_whitespace: false,
            ops: None,
            append: false,
            artifact_check: None,
        }
    }

    /// Build regex-mode args.
    fn re_args(
        path: &str,
        pat: &str,
        new: &str,
        replace_all: bool,
        count: Option<usize>,
    ) -> FileEditArgs {
        FileEditArgs {
            from_read: None,
            path: path.into(),
            old_string: pat.into(),
            new_string: new.into(),
            replace_all,
            use_regex: true,
            count,
            lines: None,
            fuzzy_whitespace: false,
            ops: None,
            append: false,
            artifact_check: None,
        }
    }

    /// Build line-range-mode args.
    fn line_args(path: &str, start: usize, end: usize, new: &str) -> FileEditArgs {
        FileEditArgs {
            from_read: None,
            path: path.into(),
            old_string: String::new(),
            new_string: new.into(),
            replace_all: false,
            use_regex: false,
            count: None,
            lines: Some(vec![start, end]),
            fuzzy_whitespace: false,
            ops: None,
            append: false,
            artifact_check: None,
        }
    }

    #[test]
    fn compute_diff_shows_changes() {
        let diff = compute_diff("a.rs", "hello\nworld", "hello\nrust");
        assert!(diff.contains("--- a.rs"));
        assert!(diff.contains("+++ a.rs"));
        assert!(diff.contains("-world"));
        assert!(diff.contains("+rust"));
    }

    #[test]
    fn prepare_for_approval_is_pure_and_returns_diff() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "hello world\n").unwrap();
        let tool = make_tool(dir.path());
        let args = lit_args("a.txt", "world", "rust", false);
        let preview = tool.prepare_for_approval(&args).unwrap();
        match preview {
            ApprovalPreview::Diff { path: p, diff } => {
                assert!(p.ends_with("a.txt"));
                assert!(diff.contains("-world") || diff.contains("world"));
                assert!(diff.contains("rust") || diff.contains("+rust"));
            }
            other => panic!("expected Diff preview, got {other:?}"),
        }
        // Must not have written the file.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world\n");
    }

    #[test]
    fn approval_preview_trait_hook_deserializes_args() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("b.txt"), "aa\n").unwrap();
        let tool = make_tool(dir.path());
        let preview = tool
            .approval_preview(&json!({
                "path": "b.txt",
                "old_string": "aa",
                "new_string": "bb"
            }))
            .expect("preview");
        assert!(matches!(preview, ApprovalPreview::Diff { .. }));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "aa\n"
        );
    }

    #[tokio::test]
    async fn file_edit_restores_boundary_markers_in_old_and_new_string() {
        // Backlog 1db26c95: BOTH edit strings restore the boundary-token
        // marker — the old_string (the agent reconstructs it from its
        // escaped view of the file; without the restore it fails to match
        // the raw token on disk — the 2026-12-24 incident's failed
        // old_string match) and the new_string (the written content must
        // carry the raw token, not the marker). Transport-safe: the marker
        // and the raw token are built from escapes — raw angle-bracket tag
        // text is stripped in text transports.
        let endoftext = "\u{3c}|endoftext|\u{3e}";
        let marker = format!(
            "\u{27e6}raw:{}\u{27e7}",
            endoftext
                .chars()
                .map(|c| format!("\\u{:04x}", c as u32))
                .collect::<String>()
        );
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("cfg.toml"),
            format!("stop = [\"{endoftext}\"]\n"),
        )
        .unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "cfg.toml",
                "old_string": format!("stop = [\"{marker}\"]"),
                "new_string": format!("stop = [\"{marker}\", \"x\"]")
            }))
            .await;
        assert!(result.success, "output: {}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("cfg.toml")).unwrap(),
            format!("stop = [\"{endoftext}\", \"x\"]\n"),
            "both old_string (matching) and new_string (writing) must \
             restore the marker to the raw boundary token"
        );
    }

    #[tokio::test]
    async fn regex_mode_restores_boundary_markers_quoted() {
        // Backlog 1db26c95, review L4: in regex mode the restored
        // old_string is a PATTERN — the raw token's `|` alternation would
        // silently match a tiny wrong fragment (here `<`), so markers
        // restore to a regex-QUOTED form that matches the raw token
        // literally. Transport-safe: built from escapes — raw
        // angle-bracket tag text is stripped in text transports.
        let endoftext = "\u{3c}|endoftext|\u{3e}";
        let marker = format!(
            "\u{27e6}raw:{}\u{27e7}",
            endoftext
                .chars()
                .map(|c| format!("\\u{:04x}", c as u32))
                .collect::<String>()
        );
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("r.txt"),
            format!("before{endoftext}after"),
        )
        .unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "r.txt",
                "old_string": marker,
                "new_string": "REPLACED",
                "use_regex": true
            }))
            .await;
        assert!(result.success, "output: {}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("r.txt")).unwrap(),
            "beforeREPLACEDafter",
            "the quoted restore must match the whole raw token, not an \
             alternation fragment"
        );
    }

    #[tokio::test]
    async fn editing_a_directory_path_returns_directory_hint() {
        // Regression (backlog #89 sibling): file_edit on a directory hit
        // read_to_string(dir) → on Windows "Access is denied. (os error 5)"
        // instead of a clear "is a directory" error naming the path kind.
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("plans")).unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"path": "plans", "old_string": "a", "new_string": "b"}))
            .await;
        assert!(!result.success, "expected error, got: {}", result.output);
        assert!(
            result.output.contains("is a directory, not a file"),
            "must name the path kind: {}",
            result.output
        );
    }

    #[test]
    fn prepare_edit_replaces_first_occurrence() {
        let args = lit_args("a.txt", "foo", "bar", false);
        let prepared = prepare_edit(&args, "foo and foo again").unwrap();
        assert_eq!(prepared.new_content, "bar and foo again");
    }

    #[test]
    fn prepare_edit_replace_all() {
        let args = lit_args("a.txt", "foo", "bar", true);
        let prepared = prepare_edit(&args, "foo and foo again").unwrap();
        assert_eq!(prepared.new_content, "bar and bar again");
    }

    #[test]
    fn prepare_edit_count_replaces_first_n() {
        let mut args = lit_args("a.txt", "foo", "bar", false);
        args.count = Some(2);
        let prepared = prepare_edit(&args, "foo foo foo").unwrap();
        assert_eq!(prepared.new_content, "bar bar foo");
    }

    /// Backlog #48 regression: a mostly-LF file with one stray CRLF used to
    /// detect as CRLF (any-CRLF-wins), so a multi-line LF needle missed.
    /// Majority-vote detection now reads the file as LF and the edit lands.
    #[test]
    fn mixed_majority_lf_file_matches_lf_old_string() {
        let args = lit_args("a.txt", "line2\nline3", "line2\nLINE3", false);
        let prepared = prepare_edit(&args, "intro\r\nline2\nline3\n").unwrap();
        assert_eq!(prepared.new_content, "intro\r\nline2\nLINE3\n");
    }

    /// Majority-CRLF mixed files keep working (guard for the vote direction).
    #[test]
    fn mixed_majority_crlf_file_matches_crlf_old_string() {
        let args = lit_args("a.txt", "b\r\nc", "b\r\nC", false);
        let prepared = prepare_edit(&args, "a\r\nb\r\nc\n").unwrap();
        assert_eq!(prepared.new_content, "a\r\nb\r\nC\n");
    }

    /// A needle spanning the file's MINORITY lines (the CRLF head a,b of an
    /// LF-majority file — c,d,e are bare-LF) matches: matching is EOL-agnostic
    /// (both sides normalized to LF), so no flipped-retry ladder is needed.
    /// The replacement is re-emitted in the file's DETECTED (majority) style;
    /// untouched bytes keep their original endings (plan be16ea36 step 2).
    #[test]
    fn mixed_file_needle_spanning_minority_lines_matches() {
        // LF majority (c,d,e tail) with a CRLF head (a,b).
        let args = lit_args("a.txt", "a\nb", "A\nB", false);
        let prepared = prepare_edit(&args, "a\r\nb\r\nc\nd\ne\n").unwrap();
        assert_eq!(prepared.new_content, "A\nB\r\nc\nd\ne\n");
    }

    /// The mirrored direction (review LOW-3): a CRLF-MAJORITY file whose
    /// needle spans the bare-LF minority lines. EOL-agnostic matching finds
    /// the span; the replacement is re-emitted in the file's detected (CRLF)
    /// style (plan be16ea36 step 2).
    #[test]
    fn mixed_majority_crlf_file_needle_spanning_bare_lf_lines_matches() {
        // CRLF majority (x,y,z,w) with a bare-LF tail (d,e).
        let args = lit_args("a.txt", "d\ne", "D\nE", false);
        let prepared = prepare_edit(&args, "x\r\ny\r\nz\r\nw\r\nd\ne\n").unwrap();
        assert_eq!(prepared.new_content, "x\r\ny\r\nz\r\nw\r\nD\r\nE\n");
    }

    /// No false positives: a needle that is genuinely absent from a
    /// mixed-ending file must still error after both attempts.
    #[test]
    fn mixed_file_needle_still_absent_errors() {
        let args = lit_args("a.txt", "zzz\nqqq", "x\ny", false);
        let result = prepare_edit(&args, "a\r\nb\nc\n");
        assert!(
            matches!(result, Err(crate::error::Error::NotFound(_))),
            "expected NotFound, got {result:?}"
        );
    }

    // ---- RED (plan be16ea36 step 1a): false drift on EOL-mismatched text ----
    // The needle below is the file's text modulo line endings (what an agent
    // reconstructs from a read, where endings are invisible), so every edit
    // here must APPLY. Current code fails each with old_string-not-found.

    /// A multi-line needle spanning BOTH ending styles of a mixed file misses
    /// under BOTH flipped attempts today: the CRLF normalization stumbles on
    /// the file's bare-LF line, the LF retry on its CRLF lines — a false
    /// drift error on verified-identical text.
    #[test]
    fn mixed_eol_file_multiline_old_string_applies() {
        // CRLF majority (first, third) with one bare-LF line (second).
        let args = lit_args(
            "a.txt",
            "first\nsecond\nthird",
            "FIRST\nSECOND\nTHIRD",
            false,
        );
        let prepared = prepare_edit(&args, "first\r\nsecond\nthird\r\n").expect(
            "the needle is the file's text modulo line endings — the edit must apply",
        );
        // The replaced region is re-emitted in the file's detected (majority)
        // style; untouched bytes keep their original endings.
        assert_eq!(prepared.new_content, "FIRST\r\nSECOND\r\nTHIRD\r\n");
    }

    /// replace_all on a mixed-ending file must replace EVERY occurrence of
    /// the text regardless of which ending style each occurrence carries —
    /// today only detected-style occurrences match (a silent partial edit,
    /// same root cause as the false drift).
    #[test]
    fn mixed_eol_replace_all_is_eol_agnostic() {
        // One CRLF occurrence + one bare-LF occurrence of the same text.
        let args = lit_args("a.txt", "x\ny", "X\nY", true);
        let prepared = prepare_edit(&args, "x\r\ny\nx\ny\n")
            .expect("every occurrence must be replaced regardless of ending style");
        assert_eq!(prepared.new_content, "X\nY\nX\nY\n");
    }

    /// fuzzy_whitespace must stay EOL-agnostic: a CRLF file whose line
    /// carries trailing whitespace defeats the per-line trailing-strip today
    /// (the strip pops a collapsed space only while it is the line's LAST
    /// emitted char — the '\r' emitted before the '\n' blocks it), so the LF
    /// needle misses. The LF-file mirror of this exact scenario matches.
    #[test]
    fn fuzzy_crlf_interior_trailing_whitespace_matches() {
        let args = fuzzy_args("a.txt", "foo\nbar", "foo\nBAR", false);
        let prepared = prepare_edit(&args, "foo  \r\nbar\r\n")
            .expect("trailing whitespace before CRLF must be ignored by fuzzy matching");
        // Interior trailing whitespace inside the match span is consumed
        // (mirrors the LF-file behavior); the file's CRLF style is kept.
        assert_eq!(prepared.new_content, "foo\r\nBAR\r\n");
    }

    /// The mixed-file false drift through fuzzy mode: same needle/content as
    /// [`mixed_eol_file_multiline_old_string_applies`] with fuzzy_whitespace
    /// enabled.
    #[test]
    fn fuzzy_mixed_eol_multiline_old_string_applies() {
        let args = fuzzy_args(
            "a.txt",
            "first\nsecond\nthird",
            "FIRST\nSECOND\nTHIRD",
            false,
        );
        let prepared = prepare_edit(&args, "first\r\nsecond\nthird\r\n").expect(
            "fuzzy matching must be EOL-agnostic — the edit must apply",
        );
        assert_eq!(prepared.new_content, "FIRST\r\nSECOND\r\nTHIRD\r\n");
    }

    #[test]
    fn prepare_edit_identical_strings_error() {
        // The in-splice guard still rejects direct prepare_edit calls (the
        // approval-preview path bypasses execute's early no-op check). The
        // reason must be the identical-strings one, not just ANY rejection.
        let args = lit_args("a.txt", "same", "same", false);
        let err = match prepare_edit(&args, "same content") {
            Ok(_) => panic!("identical strings must be rejected"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("identical"), "msg: {err}");
    }

    /// Review B (test-quality) §2 row 3: the six rejection paths of
    /// `prepare_edit` each serve a DIFFERENT recovery reason to the agent, so
    /// this table pairs every rejection with the phrase its message must carry.
    /// An `is_err()`-only check cannot tell one guard from another — a wrong
    /// reason is a product defect the test would not catch.
    #[test]
    fn edit_rejections_carry_their_recovery_reason() {
        // (case, args, content, phrase the agent's error must contain)
        let cases: Vec<(&str, FileEditArgs, &str, &str)> = vec![
            (
                "line-range start past the last line",
                line_args("a.txt", 5, 6, "X"),
                "a\nb\nc\n",
                "past the end of the file",
            ),
            (
                "line-range on an empty file",
                line_args("a.txt", 1, 1, "X"),
                "",
                "file is empty",
            ),
            (
                "line-range replacement equals the replaced lines",
                line_args("a.txt", 2, 2, "b"),
                "a\nb\nc\n",
                "produced no change",
            ),
            (
                "regex pattern matches nothing",
                re_args("a.txt", r"zzz+", "x", false, None),
                "no match here",
                "regex old_string matched nothing",
            ),
            (
                "fuzzy literal misses",
                fuzzy_args("a.txt", "zzz", "x", false),
                "no match here\n",
                "not found in file (fuzzy_whitespace)",
            ),
            (
                "fuzzy literal only differs in whitespace",
                fuzzy_args("a.txt", "a  b", "a b", false),
                "a  b\n",
                "identical after whitespace normalization",
            ),
        ];
        for (case, args, content, phrase) in cases {
            let err = match prepare_edit(&args, content) {
                Ok(_) => panic!("{case}: the edit must be rejected"),
                Err(e) => e.to_string(),
            };
            assert!(
                err.contains(phrase),
                "{case}: the error must carry {phrase:?}: {err}"
            );
        }
    }

    /// Backlog 838b6f4e D: a single-mode literal edit whose old_string
    /// equals new_string is rejected BEFORE any file I/O with the exact
    /// message — not the generic identical-strings error from deep inside
    /// the splice. Regex mode is exempt: a pattern can equal its
    /// replacement text while still changing the content (a capture-free
    /// replacement of a capture-bearing match).
    #[tokio::test]
    async fn no_op_edit_rejected_early_with_clear_message() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "same content\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "old_string": "same",
                "new_string": "same",
            }))
            .await;
        assert!(!result.success, "expected error, got: {}", result.output);
        assert!(
            result.output.contains("no-op edit: old_string equals new_string"),
            "must carry the exact message: {}",
            result.output
        );
        // The rejection happens pre-read — the file is untouched.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "same content\n"
        );
    }

    /// Regex mode is exempt from the no-op guard (backlog 838b6f4e D): a
    /// pattern can equal its replacement text while still changing the
    /// content — a capture-free replacement of a capture-bearing match.
    #[test]
    fn regex_equal_pattern_and_replacement_is_not_a_no_op() {
        let args = re_args("a.txt", "(a)", "(a)", false, None);
        let prepared = prepare_edit(&args, "a\n").unwrap();
        assert_eq!(prepared.new_content, "(a)\n");
    }

    /// Backlog 714196da: drift-class edit failures must steer the agent to a
    /// fresh read — the error text carries the re-read instruction (the
    /// EditStaleRead steering marker), so a blind retry from memory is never
    /// the only signal. Schema-mistake errors (identical strings, mode
    /// exclusivity) intentionally do NOT carry it — those are caller errors,
    /// not content-drift signals.
    #[test]
    fn drift_class_errors_carry_fresh_read_nudge() {
        use crate::agent::steering_stats::EDIT_STALE_READ_MARK;
        // Literal miss.
        let args = lit_args("a.txt", "zzz\nqqq", "x\ny", false);
        let err = prepare_edit(&args, "a\r\nb\nc\n").unwrap_err().to_string();
        assert!(err.contains(EDIT_STALE_READ_MARK), "literal miss: {err}");
        assert!(
            err.contains("old_string not found in file"),
            "literal miss must name the miss, not just the drift nudge: {err}"
        );
        // Fuzzy miss.
        let mut args = lit_args("a.txt", "zzz\nqqq", "x\ny", false);
        args.fuzzy_whitespace = true;
        let err = prepare_edit(&args, "a\r\nb\nc\n").unwrap_err().to_string();
        assert!(err.contains(EDIT_STALE_READ_MARK), "fuzzy miss: {err}");
        assert!(
            err.contains("old_string not found in file"),
            "fuzzy miss text: {err}"
        );
        // Regex miss.
        let mut args = lit_args("a.txt", "zzz", "x", false);
        args.use_regex = true;
        let err = prepare_edit(&args, "abc\n").unwrap_err().to_string();
        assert!(err.contains(EDIT_STALE_READ_MARK), "regex miss: {err}");
        // Line-range past EOF.
        let mut args = lit_args("a.txt", "", "x", false);
        args.lines = Some(vec![9, 9]);
        let err = prepare_edit(&args, "a\nb\nc\n").unwrap_err().to_string();
        assert!(err.contains(EDIT_STALE_READ_MARK), "past EOF: {err}");
        // Empty file.
        let mut args = lit_args("a.txt", "", "x", false);
        args.lines = Some(vec![1, 1]);
        let err = prepare_edit(&args, "").unwrap_err().to_string();
        assert!(err.contains(EDIT_STALE_READ_MARK), "empty file: {err}");
    }

    /// H5 (backlog e8b39d72): the emission-fragility NOTE fires at the
    /// observed ~700-char threshold on success results, and stays silent for
    /// smaller payloads.
    #[test]
    fn large_payload_note_fires_at_threshold() {
        let big = "x".repeat(EMISSION_FRAGILITY_PAYLOAD_BYTES);
        let args = lit_args("a.rs", "old", &big, false);
        let note = large_payload_note(&args).expect("note at threshold");
        assert!(note.contains("large edit payload"), "{note}");
        assert!(note.contains("emission fragility"), "{note}");
        // Just below the threshold: no note.
        let small = "x".repeat(EMISSION_FRAGILITY_PAYLOAD_BYTES - 1);
        let args = lit_args("a.rs", "old", &small, false);
        assert!(large_payload_note(&args).is_none());
    }

    /// Backlog e8b39d72 H2: emission-artifact validation — the observed decay
    /// classes are rejected pre-write with the escape-hatch message, and legit
    /// content passes. These are NOT drift-class failures (a re-read cannot
    /// fix a corrupted emission), so they must NOT carry the stale-read nudge.
    #[test]
    fn emission_artifacts_are_rejected_pre_write() {
        // (a) '## ' line start inside a .rs file (the '///' → '##' mangling).
        let args = lit_args("a.rs", "fn old() {}", "## boundary\nfn new() {}", false);
        let err = prepare_edit(&args, "fn old() {}").unwrap_err().to_string();
        assert!(err.contains("emission artifact"), "markdown: {err}");
        assert!(err.contains("markdown-heading"), "{err}");
        assert!(!err.contains("Re-read the file"), "not a drift failure: {err}");
        // (b) Sentinel whole-value (the fragment-replacement artifact).
        let args = lit_args("a.rs", "fn old() {}", "placeholder", false);
        let err = prepare_edit(&args, "fn old() {}").unwrap_err().to_string();
        assert!(err.contains("sentinel-shaped"), "{err}");
        // (c) Adjacent byte-identical doc lines (the duplication artifact).
        let args = lit_args(
            "a.rs",
            "/// Does a thing.",
            "/// Does a thing.\n/// Does a thing.\nfn f() {}",
            false,
        );
        let err = prepare_edit(&args, "/// Does a thing.\nfn f() {}")
            .unwrap_err()
            .to_string();
        assert!(err.contains("duplicated adjacent doc line"), "{err}");
        // (d) Truncation: an edit that grows the delimiter deficit.
        let args = lit_args("a.rs", "fn old() { /* keep */ }", "fn new() {", false);
        let err = prepare_edit(&args, "fn old() { /* keep */ }\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unbalanced delimiters"), "{err}");
    }

    /// Backlog e8b39d72 H2: the validation must not false-positive on legit
    /// content — markdown headings in .md files, placeholder as a substring,
    /// brace-bearing string literals, non-code extensions, and balanced
    /// additions all pass.
    #[test]
    fn emission_artifact_validation_allows_legit_content() {
        // A '## ' line in a MARKDOWN file is legit.
        let args = lit_args("README.md", "old", "## Heading\nnew", false);
        assert!(prepare_edit(&args, "old\n").is_ok());
        // 'placeholder' as a SUBSTRING (not a whole-value) is legit.
        let args = lit_args("a.rs", "old", "let placeholder_count = 1;", false);
        assert!(prepare_edit(&args, "old\n").is_ok());
        // A '## ' sequence mid-line (inside a string) is not a line start.
        let args = lit_args("a.rs", "old", "let s = \"x ## y\";", false);
        assert!(prepare_edit(&args, "old\n").is_ok());
        // Non-code extensions skip the heading check entirely.
        let args = lit_args("notes.txt", "old", "## Note\nnew", false);
        assert!(prepare_edit(&args, "old\n").is_ok());
        // Brace-bearing string literals in a balanced addition pass the
        // smoke-parse (the lexer skips string contents).
        let args = lit_args(
            "a.rs",
            "old",
            "fn new() { let x = \"{oops\"; let y = r#\"{raw\"#; }",
            false,
        );
        assert!(prepare_edit(&args, "old\n").is_ok());
        // A pre-existing unbalanced file is not this edit's fault (delta
        // scoping): the balance deficit does not grow.
        let args = lit_args("a.rs", "fn old() {", "fn old() { /* still */", false);
        let broken = "fn old() {\n"; // already unbalanced
        assert!(prepare_edit(&args, broken).is_ok());
    }

    #[test]
    fn crlf_file_matches_lf_old_string() {
        // A CRLF file should match an old_string written with LF endings.
        let args = lit_args("a.txt", "line one\nline two", "line one\nLINE TWO", false);
        let content = "line one\r\nline two\r\n";
        let prepared = prepare_edit(&args, content).unwrap();
        // The file's CRLF endings must be preserved.
        assert_eq!(prepared.new_content, "line one\r\nLINE TWO\r\n");
    }

    #[test]
    fn lf_file_matches_crlf_old_string() {
        // An LF file should match an old_string written with CRLF endings.
        let args = lit_args(
            "a.txt",
            "line one\r\nline two",
            "line one\r\nLINE TWO",
            false,
        );
        let content = "line one\nline two\n";
        let prepared = prepare_edit(&args, content).unwrap();
        // The file's LF endings must be preserved.
        assert_eq!(prepared.new_content, "line one\nLINE TWO\n");
    }

    #[test]
    fn crlf_file_preserves_crlf_after_edit() {
        // After editing a CRLF file, the result must still use CRLF throughout.
        let args = lit_args("a.txt", "foo\nbar", "foo\nbaz\nqux", false);
        let content = "foo\r\nbar\r\n";
        let prepared = prepare_edit(&args, content).unwrap();
        assert_eq!(prepared.new_content, "foo\r\nbaz\r\nqux\r\n");
        // No bare LF should remain in the output.
        assert!(
            !prepared.new_content.contains('\n')
                || prepared.new_content.matches("\r\n").count()
                    == prepared.new_content.matches('\n').count(),
            "all newlines must be CRLF"
        );
    }

    #[test]
    fn crlf_file_replace_all_with_lf_strings() {
        // replace_all should also normalize line endings.
        let args = lit_args("a.txt", "x\ny", "z\nw", true);
        let content = "x\r\ny\r\nx\r\ny\r\n";
        let prepared = prepare_edit(&args, content).unwrap();
        assert_eq!(prepared.new_content, "z\r\nw\r\nz\r\nw\r\n");
    }

    // ---- regex mode ----

    #[test]
    fn regex_replaces_first_match_by_default() {
        let args = re_args("a.txt", r"\d+", "N", false, None);
        let prepared = prepare_edit(&args, "a1 b2 c3").unwrap();
        assert_eq!(prepared.new_content, "aN b2 c3");
    }

    #[test]
    fn regex_replace_all() {
        let args = re_args("a.txt", r"\d+", "N", true, None);
        let prepared = prepare_edit(&args, "a1 b2 c3").unwrap();
        assert_eq!(prepared.new_content, "aN bN cN");
    }

    #[test]
    fn regex_count_replaces_first_n() {
        let args = re_args("a.txt", r"\d+", "N", false, Some(2));
        let prepared = prepare_edit(&args, "a1 b2 c3").unwrap();
        assert_eq!(prepared.new_content, "aN bN c3");
    }

    #[test]
    fn regex_capture_groups() {
        // vi-style: swap two words using capture groups ($1/$2).
        let args = re_args("a.txt", r"(\w+) (\w+)", "$2 $1", false, None);
        let prepared = prepare_edit(&args, "hello world").unwrap();
        assert_eq!(prepared.new_content, "world hello");
    }

    #[test]
    fn regex_invalid_pattern_errors() {
        let args = re_args("a.txt", r"(unclosed", "x", false, None);
        let err = prepare_edit(&args, "anything").unwrap_err();
        // The error must be actionable: point at literal mode. A mutation
        // tool never silently falls back — wrong-text edits would result.
        let msg = err.to_string();
        assert!(msg.contains("invalid regex"), "names the problem: {msg}");
        assert!(msg.contains("literal"), "suggests literal mode: {msg}");
    }

    #[test]
    fn regex_crlf_file_lf_pattern() {
        // An LF `\n` in the pattern must match a CRLF file's line ending.
        let args = re_args("a.txt", "one\ntwo", "one\nTWO", false, None);
        let content = "one\r\ntwo\r\n";
        let prepared = prepare_edit(&args, content).unwrap();
        assert_eq!(prepared.new_content, "one\r\nTWO\r\n");
    }

    #[test]
    fn regex_anchored_line_start() {
        // vi-style `^` anchor: prepend a comment marker to the fn line.
        let args = re_args("a.txt", r"(?m)^fn ", "pub fn ", true, None);
        let content = "fn a() {}\nfn b() {}\n";
        let prepared = prepare_edit(&args, content).unwrap();
        assert_eq!(prepared.new_content, "pub fn a() {}\npub fn b() {}\n");
    }

    #[tokio::test]
    async fn edits_file() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "old_string": "world",
                "new_string": "rust",
            }))
            .await;
        assert!(result.success);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello rust"
        );
        assert!(result.data.unwrap()["diff"]
            .as_str()
            .unwrap()
            .contains("+hello rust"));
    }

    #[tokio::test]
    async fn path_traversal_rejected() {
        // The escape target EXISTS beside the sandbox root, so the refusal
        // comes from the containment check (PathOutsideRoot) — not from an
        // incidental "parent directory does not exist" error. The reason the
        // agent reads and the untouched outside file are both asserted.
        let base = tempdir().unwrap();
        let root = base.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let outside = base.path().join("outside.txt");
        std::fs::write(&outside, "secret").unwrap();
        let tool = make_tool(&root);
        let result = tool
            .execute(json!({
                "path": "../outside.txt",
                "old_string": "secret",
                "new_string": "pwned",
            }))
            .await;
        assert!(
            !result.success,
            "the edit escaped the root: {}",
            result.output
        );
        assert!(
            result.output.contains("path outside project root"),
            "the refusal must name the sandbox reason: {}",
            result.output
        );
        // Nothing outside the root was touched.
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "secret");
    }

    // ---- line-range mode (lines: [start, end]) ----

    #[test]
    fn prepare_edit_lines_replaces_range() {
        // Replace lines 2-3 of "a\nb\nc\nd\n" with "X" → "a\nX\nd\n".
        let args = line_args("a.txt", 2, 3, "X");
        let prepared = prepare_edit(&args, "a\nb\nc\nd\n").unwrap();
        assert_eq!(prepared.new_content, "a\nX\nd\n");
    }

    #[test]
    fn prepare_edit_lines_replaces_single_line() {
        // start == end replaces exactly one line.
        let args = line_args("a.txt", 2, 2, "REPLACED");
        let prepared = prepare_edit(&args, "a\nb\nc\n").unwrap();
        assert_eq!(prepared.new_content, "a\nREPLACED\nc\n");
    }

    #[test]
    fn prepare_edit_lines_clamps_end() {
        // end_line beyond the file length clamps to the last line.
        let args = line_args("a.txt", 2, 99, "X");
        let prepared = prepare_edit(&args, "a\nb\nc\n").unwrap();
        // Lines 2..end (b, c) replaced with X → "a\nX\n".
        assert_eq!(prepared.new_content, "a\nX\n");
    }

    #[test]
    fn prepare_edit_lines_replaces_through_last_line() {
        // Replacing the final line preserves the trailing newline.
        let args = line_args("a.txt", 3, 3, "Z");
        let prepared = prepare_edit(&args, "a\nb\nc\n").unwrap();
        assert_eq!(prepared.new_content, "a\nb\nZ\n");
    }

    #[test]
    fn prepare_edit_lines_start_gt_end_errors() {
        let args = line_args("a.txt", 3, 2, "X");
        let result = prepare_edit(&args, "a\nb\nc\n");
        assert!(result.is_err());
        let msg = format!("{}", result.unwrap_err());
        assert!(msg.contains("lines[1]"), "msg: {msg}");
    }

    #[test]
    fn prepare_edit_lines_one_element_array_errors() {
        // A 1-element `lines` array is the new shape of the observed
        // malformed-call class (the old start_line-without-end_line — live
        // incident: 5 consecutive identical failures); the error must carry
        // the exact expected arguments so the model can self-correct on the
        // first attempt.
        let mut args = line_args("a.txt", 2, 3, "X");
        args.lines = Some(vec![2]);
        let result = prepare_edit(&args, "a\nb\nc\n");
        assert!(result.is_err());
        let msg = format!("{}", result.unwrap_err());
        assert!(msg.contains("exactly [start, end]"), "msg: {msg}");
        assert!(msg.contains("Expected arguments"), "msg: {msg}");
        assert!(msg.contains("\"lines\""), "msg: {msg}");
    }

    #[test]
    fn prepare_edit_lines_zero_start_errors() {
        let args = line_args("a.txt", 0, 2, "X");
        let result = prepare_edit(&args, "a\nb\nc\n");
        assert!(result.is_err());
        let msg = format!("{}", result.unwrap_err());
        assert!(msg.contains("lines[0]"), "msg: {msg}");
    }

    #[test]
    fn prepare_edit_lines_three_element_array_errors() {
        // A 3-element `lines` array is likewise rejected — exactly two.
        let mut args = line_args("a.txt", 1, 1, "X");
        args.lines = Some(vec![1, 2, 3]);
        let result = prepare_edit(&args, "a\nb\n");
        assert!(result.is_err());
        let msg = format!("{}", result.unwrap_err());
        assert!(msg.contains("exactly [start, end]"), "msg: {msg}");
    }

    #[test]
    fn prepare_edit_lines_crlf_preserved() {
        // A CRLF file: new_string written with LF is normalized to CRLF.
        let args = line_args("a.txt", 2, 3, "X\nY");
        let content = "a\r\nb\r\nc\r\nd\r\n";
        let prepared = prepare_edit(&args, content).unwrap();
        assert_eq!(prepared.new_content, "a\r\nX\r\nY\r\nd\r\n");
        // No bare LF should remain.
        assert!(
            prepared.new_content.matches("\r\n").count()
                == prepared.new_content.matches('\n').count(),
            "all newlines must be CRLF"
        );
    }

    #[test]
    fn prepare_edit_lines_multiline_new_string() {
        // new_string spanning multiple lines replaces the range cleanly.
        let args = line_args("a.txt", 1, 1, "alpha\nbeta");
        let prepared = prepare_edit(&args, "old\nkeep\n").unwrap();
        assert_eq!(prepared.new_content, "alpha\nbeta\nkeep\n");
    }

    #[test]
    fn prepare_edit_lines_diff_renders() {
        // The diff must contain -/+ lines for the replaced range.
        let args = line_args("a.txt", 2, 2, "REPLACED");
        let prepared = prepare_edit(&args, "a\nb\nc\n").unwrap();
        assert!(
            prepared.diff.contains("-b"),
            "diff should show removed line: {}",
            prepared.diff
        );
        assert!(
            prepared.diff.contains("+REPLACED"),
            "diff should show added line: {}",
            prepared.diff
        );
    }

    #[test]
    fn prepare_edit_empty_old_string_errors() {
        // An empty old_string in string-matching mode must error, not insert
        // new_string between every character (Rust's str::replace with an empty
        // needle matches at every position — silent corruption). Line-range
        // mode is exempt (it doesn't use old_string).
        let mut args = lit_args("a.txt", "", "X", false);
        let result = prepare_edit(&args, "a\nb\nc\n");
        assert!(result.is_err(), "empty old_string must error");
        let msg = format!("{}", result.unwrap_err());
        assert!(msg.contains("old_string is empty"), "msg: {msg}");

        // use_regex with an empty pattern must also error.
        args.use_regex = true;
        let result = prepare_edit(&args, "a\nb\nc\n");
        assert!(result.is_err(), "empty regex pattern must error");
    }

    #[tokio::test]
    async fn edits_file_by_line_range() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\nd\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "lines": [2, 3],
                "new_string": "X",
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nX\nd\n"
        );
        // The diff in the result data should show the change.
        let data = result.data.unwrap();
        let diff = data["diff"].as_str().unwrap();
        assert!(diff.contains("-b") || diff.contains("-c"));
        assert!(diff.contains("+X"));
    }

    // ---- fuzzy_whitespace mode ----

    /// Build literal-mode args with fuzzy_whitespace=true.
    fn fuzzy_args(path: &str, old: &str, new: &str, replace_all: bool) -> FileEditArgs {
        FileEditArgs {
            from_read: None,
            path: path.into(),
            old_string: old.into(),
            new_string: new.into(),
            replace_all,
            use_regex: false,
            count: None,
            lines: None,
            fuzzy_whitespace: true,
            ops: None,
            append: false,
            artifact_check: None,
        }
    }

    #[test]
    fn fuzzy_matches_tab_vs_space() {
        // Content uses a tab; old_string uses a space. Fuzzy matches.
        let args = fuzzy_args("a.txt", "fn foo()", "fn bar()", false);
        let prepared = prepare_edit(&args, "fn\tfoo()\n").unwrap();
        assert_eq!(prepared.new_content, "fn bar()\n");
    }

    #[test]
    fn fuzzy_matches_extra_trailing_space() {
        // Content has trailing spaces the old_string omits. Fuzzy matches the
        // non-whitespace region; the trailing spaces are OUTSIDE the match, so
        // they're preserved (the splice only replaces "let x = 1;").
        let args = fuzzy_args("a.txt", "let x = 1;", "let y = 2;", false);
        let prepared = prepare_edit(&args, "let x = 1;   \n").unwrap();
        assert_eq!(prepared.new_content, "let y = 2;   \n");
    }

    #[test]
    fn fuzzy_collapses_runs() {
        // Multiple spaces collapse to one for matching.
        let args = fuzzy_args("a.txt", "a b c", "X", false);
        let prepared = prepare_edit(&args, "a    b     c\n").unwrap();
        assert_eq!(prepared.new_content, "X\n");
    }

    #[test]
    fn fuzzy_preserves_surrounding_whitespace() {
        // Bytes OUTSIDE the match (indentation + trailing) are preserved.
        let args = fuzzy_args("a.txt", "fn foo()", "BAR", false);
        let prepared = prepare_edit(&args, "  fn\tfoo()  \n").unwrap();
        assert_eq!(prepared.new_content, "  BAR  \n");
    }

    #[test]
    fn fuzzy_count_replaces_first_n() {
        // Replace the first 2 of 3 matches.
        let mut args = fuzzy_args("a.txt", "foo", "bar", false);
        args.count = Some(2);
        let prepared = prepare_edit(&args, "foo  foo  foo\n").unwrap();
        assert_eq!(prepared.new_content, "bar  bar  foo\n");
    }

    #[test]
    fn fuzzy_replace_all() {
        let args = fuzzy_args("a.txt", "foo", "bar", true);
        let prepared = prepare_edit(&args, "foo  foo  foo\n").unwrap();
        assert_eq!(prepared.new_content, "bar  bar  bar\n");
    }

    #[test]
    fn fuzzy_crlf_file() {
        // CRLF content, LF old_string, fuzzy → matches + CRLF preserved.
        let args = fuzzy_args("a.txt", "fn foo()", "fn bar()", false);
        let content = "fn\tfoo()\r\nnext\r\n";
        let prepared = prepare_edit(&args, content).unwrap();
        assert_eq!(prepared.new_content, "fn bar()\r\nnext\r\n");
    }

    #[test]
    fn fuzzy_ignored_in_regex_mode() {
        // use_regex=true + fuzzy=true: fuzzy is ignored, regex path runs.
        let args = FileEditArgs {
            from_read: None,
            path: "a.txt".into(),
            old_string: r"\d+".into(),
            new_string: "N".into(),
            replace_all: false,
            use_regex: true,
            count: None,
            lines: None,
            fuzzy_whitespace: true, // ignored in regex mode
            ops: None,
            append: false,
            artifact_check: None,
        };
        let prepared = prepare_edit(&args, "a1 b2\n").unwrap();
        assert_eq!(prepared.new_content, "aN b2\n");
    }

    #[tokio::test]
    async fn fuzzy_edits_file_end_to_end() {
        let dir = tempdir().unwrap();
        // File uses a tab where the edit specifies a space.
        std::fs::write(dir.path().join("a.txt"), "fn\tmain() {}\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "old_string": "fn main() {}",
                "new_string": "pub fn main() {}",
                "fuzzy_whitespace": true,
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "pub fn main() {}\n"
        );
    }

    #[test]
    fn fuzzy_multibyte_utf8_in_match() {
        // A multi-byte UTF-8 char (é = 2 bytes) inside the matched region.
        // The offset mapping uses char.len_utf8() for the end bound — verify
        // it doesn't split the char or miscompute the splice region.
        let args = fuzzy_args("a.txt", "café au lait", "coffee", false);
        let prepared = prepare_edit(&args, "café\t au  lait\n").unwrap();
        assert_eq!(prepared.new_content, "coffee\n");
    }

    #[test]
    fn fuzzy_match_at_end_of_file() {
        // Match spanning to the very last byte (no trailing newline). The end
        // bound uses hay_offsets[n_end-1] + char_len; when n_end ==
        // norm_hay.len() this must still resolve correctly.
        let args = fuzzy_args("a.txt", "fn\tfoo()", "fn bar()", false);
        let prepared = prepare_edit(&args, "fn\tfoo()").unwrap();
        assert_eq!(prepared.new_content, "fn bar()");
    }

    #[test]
    fn fuzzy_preserves_leading_whitespace() {
        // Indentation before the match is preserved (outside the splice).
        let args = fuzzy_args("a.txt", "let x = 1;", "let y = 2;", false);
        let prepared = prepare_edit(&args, "    let x = 1;\n").unwrap();
        assert_eq!(prepared.new_content, "    let y = 2;\n");
    }

    #[test]
    fn fuzzy_internal_tab_included_in_splice() {
        // A tab BETWEEN two words is internal to the match — it's included in
        // the splice region (replaced), not preserved. "fn\tfoo()" matching
        // "fn foo()" → the whole "fn\tfoo()" is replaced by new_string.
        let args = fuzzy_args("a.txt", "fn foo()", "pub fn bar()", false);
        let prepared = prepare_edit(&args, "  fn\tfoo()  \n").unwrap();
        // Indent + trailing preserved; the "fn\tfoo()" region replaced.
        assert_eq!(prepared.new_content, "  pub fn bar()  \n");
    }

    // ---- ops mode (compact line ops + anchor items) ----

    /// Build batch-mode args with empty single-edit fields.
    fn batch_args(path: &str, items: Vec<EditItem>) -> FileEditArgs {
        FileEditArgs {
            from_read: None,
            path: path.into(),
            old_string: String::new(),
            new_string: String::new(),
            replace_all: false,
            use_regex: false,
            count: None,
            lines: None,
            fuzzy_whitespace: false,
            ops: Some(items.iter().map(|i| serde_json::to_value(i).unwrap()).collect()),
            append: false,
            artifact_check: None,
        }
    }

    #[test]
    fn artifact_check_false_is_the_escape_hatch() {
        // Backlog 08d2125d: a legitimate restructure that grows the delimiter
        // balance is rejected by default (with the per-op attribution), and
        // the explicit artifact_check=false applies the same array.
        let content = "fn f() {\n    a();\n}\n";
        let mut args = batch_args("a.rs", vec![]);
        args.ops = Some(vec![json!("r3:    } else {")]);
        let err = prepare_edit(&args, content)
            .expect_err("the guard trips by default")
            .to_string();
        assert!(err.contains("unbalanced delimiters"), "{err}");
        assert!(err.contains("ops[0]"), "{err}");
        args.artifact_check = Some(false);
        let prepared = prepare_edit(&args, content).unwrap();
        assert_eq!(prepared.new_content, "fn f() {\n    a();\n    } else {\n");
    }

    #[test]
    fn multi_edit_batch_applies_all_items_in_order() {
        // Three anchors applied IN ORDER: item 2's anchor ("fn a2() {}") is
        // CREATED by item 1, so a parallel/out-of-order application could
        // never produce this result.
        let args = batch_args(
            "a.rs",
            vec![
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn a() {}".into(),
                    new_string: "fn a2() {}".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn a2() {}".into(),
                    new_string: "fn a3() {}".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn b() {}".into(),
                    new_string: "fn b2() {}".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
            ],
        );
        let prepared = prepare_edit(&args, "fn a() {}\nfn b() {}\n").unwrap();
        assert_eq!(prepared.new_content, "fn a3() {}\nfn b2() {}\n");
    }

    #[tokio::test]
    async fn multi_edit_batch_is_atomic_on_failure() {
        // Item 2's anchor doesn't exist → the whole batch fails and the file
        // on disk stays byte-identical (NO write), with the error naming the
        // failing item's index and anchor.
        let dir = tempdir().unwrap();
        let original = "fn a() {}\nfn b() {}\n";
        std::fs::write(dir.path().join("a.rs"), original).unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.rs",
                "ops": [
                    {"old_string": "fn a() {}", "new_string": "fn a2() {}"},
                    {"old_string": "fn missing() {}", "new_string": "fn x() {}"}
                ]
            }))
            .await;
        assert!(!result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            original
        );
        assert!(result.output.contains("edit 2/2"), "{}", result.output);
        assert!(result.output.contains("fn missing()"), "{}", result.output);
    }

    #[tokio::test]
    async fn batch_mode_with_stringified_null_old_new_applies_the_batch() {
        // Backlog 9118714a: the transport stringifies JSON null for string
        // params into the literal string "null" — a batch call carrying
        // old_string:"null"/new_string:"null" tripped the false
        // "ops is mutually exclusive with old_string" error, making batch
        // mode unusable through the transport. The dispatch seam drops the
        // artifact from OPTIONAL properties; composed here with the tool
        // exactly as the seam composes them, the batch applies. The per-item
        // old_string/new_string are REQUIRED inside the item schema, so the
        // defense never touches them.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        let tool = make_tool(dir.path());
        let mut args = json!({
            "path": "a.rs",
            "ops": [
                {"old_string": "fn a() {}", "new_string": "fn a2() {}"},
                {"old_string": "fn b() {}", "new_string": "fn b2() {}"}
            ],
            "old_string": "null",
            "new_string": "null"
        });
        crate::tool::drop_stringified_nulls(&tool.schema().parameters, &mut args);
        let result = tool.execute(args).await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            "fn a2() {}\nfn b2() {}\n"
        );
    }

    #[test]
    fn file_edit_optional_string_params_advertise_nullable() {
        // Backlog 9118714a: optional string params advertise
        // ["string", "null"] so explicit JSON null is legal end-to-end —
        // the spawn_agent.model precedent mirrored onto this tool.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let params = tool.schema().parameters;
        for field in ["old_string", "new_string"] {
            let ty = &params["properties"][field]["type"];
            assert!(
                ty.as_array()
                    .is_some_and(|t| t.contains(&json!("string")) && t.contains(&json!("null"))),
                "{field} must advertise [\"string\", \"null\"], got: {ty}"
            );
        }
    }

    #[test]
    fn multi_edit_batch_rejects_ambiguous_anchor_without_count() {
        // "x" matches twice → rejected unless the item sets count.
        let args = batch_args(
            "a.txt",
            vec![EditItem {
                from_read: None, lines: None,
                old_string: "x".into(),
                new_string: "y".into(),
                count: None,
                fuzzy_whitespace: None,
            }],
        );
        let err = prepare_edit(&args, "x\nx\n").unwrap_err();
        assert!(err.to_string().contains("ambiguous"), "{}", err);
        // With count: Some(2) the same batch succeeds, replacing both.
        let args = batch_args(
            "a.txt",
            vec![EditItem {
                from_read: None, lines: None,
                old_string: "x".into(),
                new_string: "y".into(),
                count: Some(2),
                fuzzy_whitespace: None,
            }],
        );
        let prepared = prepare_edit(&args, "x\nx\n").unwrap();
        assert_eq!(prepared.new_content, "y\ny\n");
    }

    #[test]
    fn multi_edit_batch_renders_one_combined_diff() {
        // ONE diff covering every item's change (not one diff per item).
        let args = batch_args(
            "a.rs",
            vec![
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn a() {}".into(),
                    new_string: "fn a2() {}".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn b() {}".into(),
                    new_string: "fn b2() {}".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
            ],
        );
        let prepared = prepare_edit(&args, "fn a() {}\nfn b() {}\n").unwrap();
        assert!(prepared.diff.contains("-fn a() {}"), "{}", prepared.diff);
        assert!(prepared.diff.contains("+fn a2() {}"), "{}", prepared.diff);
        assert!(prepared.diff.contains("-fn b() {}"), "{}", prepared.diff);
        assert!(prepared.diff.contains("+fn b2() {}"), "{}", prepared.diff);
    }

    #[test]
    fn multi_edit_batch_rejects_single_edit_fields() {
        // Mutual exclusivity: ops + old_string / use_regex / line-range.
        let mut args = batch_args(
            "a.txt",
            vec![EditItem {
                from_read: None, lines: None,
                old_string: "x".into(),
                new_string: "y".into(),
                count: None,
                fuzzy_whitespace: None,
            }],
        );
        // Plan b583528b: only a pair where BOTH halves look like a real
        // edit is genuinely ambiguous and still rejects; placeholder /
        // empty-half filler is ignored instead — see
        // ops_with_placeholder_top_level_old_string_applies_the_ops.
        args.old_string = "z".into();
        args.new_string = "w".into();
        assert!(prepare_edit(&args, "x\n").is_err());

        let mut args = batch_args(
            "a.txt",
            vec![EditItem {
                from_read: None, lines: None,
                old_string: "x".into(),
                new_string: "y".into(),
                count: None,
                fuzzy_whitespace: None,
            }],
        );
        args.use_regex = true;
        assert!(prepare_edit(&args, "x\n").is_err());

        let mut args = batch_args(
            "a.txt",
            vec![EditItem {
                from_read: None, lines: None,
                old_string: "x".into(),
                new_string: "y".into(),
                count: None,
                fuzzy_whitespace: None,
            }],
        );
        args.lines = Some(vec![1, 1]);
        assert!(prepare_edit(&args, "x\n").is_err());
    }

    // ---- append mode ----

    /// Build append-mode args with every other field at its default.
    fn append_args(path: &str, new_string: &str) -> FileEditArgs {
        FileEditArgs {
            from_read: None,
            path: path.into(),
            old_string: String::new(),
            new_string: new_string.into(),
            replace_all: false,
            use_regex: false,
            count: None,
            lines: None,
            fuzzy_whitespace: false,
            ops: None,
            append: true,
            artifact_check: None,
        }
    }

    #[test]
    fn append_mode_adds_text_at_eof_in_file_style() {
        // CRLF file already ending in a newline: no extra prefix (no blank
        // line), appended block re-emitted in CRLF.
        let args = append_args("a.txt", "x\ny");
        let prepared = prepare_edit(&args, "a\r\nb\r\n").unwrap();
        assert_eq!(prepared.new_content, "a\r\nb\r\nx\r\ny");

        // LF file WITHOUT a trailing newline: the detected ending prefixes
        // the appended text so it starts on a fresh line.
        let prepared = prepare_edit(&args, "a\nb").unwrap();
        assert_eq!(prepared.new_content, "a\nb\nx\ny");

        // Empty file: no style to preserve — the caller's text verbatim.
        let prepared = prepare_edit(&args, "").unwrap();
        assert_eq!(prepared.new_content, "x\ny");
    }

    #[tokio::test]
    async fn append_mode_errors_when_file_missing() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"path": "missing.txt", "append": true, "new_string": "hi"}))
            .await;
        assert!(!result.success, "{}", result.output);
        assert!(result.output.contains("file_write"), "{}", result.output);
    }

    #[test]
    fn append_mode_diff_is_pure_addition() {
        let args = append_args("a.txt", "tail");
        let prepared = prepare_edit(&args, "a\nb\n").unwrap();
        assert!(prepared.diff.contains("+tail"), "{}", prepared.diff);
        // No removal lines (the "---" file header aside).
        assert!(
            !prepared
                .diff
                .lines()
                .any(|l| l.starts_with('-') && !l.starts_with("---")),
            "{}",
            prepared.diff
        );
    }

    #[test]
    fn append_mode_rejects_conflicting_fields() {
        let mut args = append_args("a.txt", "tail");
        args.old_string = "x".into();
        assert!(prepare_edit(&args, "x\n").is_err());

        let mut args = append_args("a.txt", "tail");
        args.ops = Some(vec![serde_json::to_value(EditItem {
            from_read: None, lines: None,
            old_string: "x".into(),
            new_string: "y".into(),
            count: None,
            fuzzy_whitespace: None,
        })
        .unwrap()]);
        assert!(prepare_edit(&args, "x\n").is_err());

        let mut args = append_args("a.txt", "tail");
        args.lines = Some(vec![1, 1]);
        assert!(prepare_edit(&args, "x\n").is_err());

        let mut args = append_args("a.txt", "tail");
        args.use_regex = true;
        assert!(prepare_edit(&args, "x\n").is_err());
    }

    /// Backlog c19ec2ff (a): append mode with an empty/omitted new_string is
    /// the ensure-final-newline affordance — the one-call way to restore a
    /// file's missing trailing newline WITHOUT the newline byte having to
    /// survive the delivered arguments (the 2027-01-25 restore attempts
    /// failed because the trailing newline never arrived: the single-mode
    /// no-op guard and the r-op payload-equals rejection both saw
    /// newline-less strings, forcing a shell fallback).
    #[test]
    fn append_empty_new_string_ensures_final_newline() {
        // LF file missing the trailing newline: exactly one '\n' added.
        let args = append_args("a.txt", "");
        let prepared = prepare_edit(&args, "alpha\n}").unwrap();
        assert_eq!(prepared.new_content, "alpha\n}\n");
        assert!(
            prepared
                .notes
                .iter()
                .any(|n| n.contains("ensured final newline")),
            "notes: {:?}",
            prepared.notes
        );

        // CRLF file: the detected CRLF ending is added.
        let prepared = prepare_edit(&args, "alpha\r\n}").unwrap();
        assert_eq!(prepared.new_content, "alpha\r\n}\r\n");

        // Already terminated: idempotent — unchanged content + a note.
        let prepared = prepare_edit(&args, "alpha\n}\n").unwrap();
        assert_eq!(prepared.new_content, "alpha\n}\n");
        assert!(
            prepared
                .notes
                .iter()
                .any(|n| n.contains("already ends with a newline")),
            "notes: {:?}",
            prepared.notes
        );

        // Empty file: nothing to ensure — no bytes added.
        let prepared = prepare_edit(&args, "").unwrap();
        assert_eq!(prepared.new_content, "");
    }

    /// Backlog c19ec2ff (a): end-to-end restore — append with an OMITTED
    /// new_string must leave the file ending with exactly one newline
    /// (byte-exact, no shell fallback).
    #[tokio::test]
    async fn append_empty_restores_missing_eof_newline_byte_exactly() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\n}").unwrap();
        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"path": "a.txt", "append": true})).await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "alpha\n}\n"
        );
    }

    /// Backlog c19ec2ff (b): an empty ops array is treated as absent — the
    /// caller populated old_string/new_string and merely passed [] for the
    /// unused field (hit twice mid-plan 2027-01-25: validate_ops' "ops is
    /// empty" hard error made the obvious single edit impossible).
    #[tokio::test]
    async fn empty_ops_array_falls_back_to_single_edit() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "same content\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "old_string": "same",
                "new_string": "SAME",
                "ops": [],
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "SAME content\n"
        );

        // ops:[] must not trip append mode's ops mutual-exclusion either.
        std::fs::write(dir.path().join("b.txt"), "x\n").unwrap();
        let result = tool
            .execute(json!({"path": "b.txt", "append": true, "new_string": "y", "ops": []}))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "x\ny"
        );

        // ops:[] with nothing else falls through to string mode's validation.
        let result = tool.execute(json!({"path": "a.txt", "ops": []})).await;
        assert!(!result.success);
        assert!(
            result.output.contains("old_string is empty"),
            "{}",
            result.output
        );
    }

    /// Backlog c19ec2ff (a) pin: the no-op guard and the splice are
    /// byte-exact — new_string differing from old_string ONLY by a trailing
    /// newline is NOT a no-op and restores the missing EOF newline with no
    /// doubled newline. Locks the byte-faithfulness the 2027-01-25 session
    /// doubted (BUG 330dd32d): the restore failed because the trailing
    /// newline never arrived in the args, not because the engine trims it.
    #[tokio::test]
    async fn single_mode_trailing_newline_edit_restores_eof_newline() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\n}").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "old_string": "alpha\n}",
                "new_string": "alpha\n}\n",
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "alpha\n}\n"
        );
    }

    #[test]
    fn multi_edit_batch_rejects_empty_anchor_with_clean_error() {
        // Review H1: an empty-anchor batch item used to reach a
        // subtraction-underflow panic in the EOL-agnostic core (an empty
        // needle matches at position 0 → map_lf_region_to_original(0, 0) →
        // lf_offsets[m_end - 1] underflow). Rejected with a clean
        // InvalidInput naming the item index instead.
        let args = batch_args(
            "a.txt",
            vec![EditItem {
                from_read: None, lines: None,
                old_string: String::new(),
                new_string: "x".into(),
                count: None,
                fuzzy_whitespace: None,
            }],
        );
        let err = prepare_edit(&args, "content\n").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("empty old_string"), "{msg}");
        assert!(msg.contains("edit 1/1"), "{msg}");
    }

    #[test]
    fn ops_compact_verbs_and_anchors_apply_through_file_edit() {
        let mut args = batch_args("a.txt", vec![]);
        args.ops = Some(vec![
            json!("d1"),
            json!({"old_string": "c", "new_string": "C"}),
        ]);
        let prepared = prepare_edit(&args, "a\nb\nc\n").expect("ops apply");
        assert_eq!(prepared.new_content, "b\nC\n");
        assert!(prepared.diff.contains("--- a.txt"), "{}", prepared.diff);
    }

    #[test]
    fn ops_legacy_edits_alias_still_deserializes() {
        // The advertised name is `ops`; the pre-rename `edits` key keeps
        // working as a serde alias (old habits, stored transcripts).
        let args: FileEditArgs = serde_json::from_value(json!({
            "path": "a.txt",
            "edits": [{"old_string": "a", "new_string": "b"}]
        }))
        .expect("the legacy edits key must stay accepted");
        assert_eq!(args.ops.as_ref().map(|v| v.len()), Some(1));
    }

    #[test]
    fn ops_schema_advertises_the_compact_grammar() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let params = tool.schema().parameters;
        let ops = &params["properties"]["ops"];
        assert!(ops.is_object(), "ops must be advertised: {params}");
        assert!(
            params["properties"].get("edits").is_none(),
            "the legacy edits key must not be advertised: {params}"
        );
        let text = ops.to_string();
        // The delete hint is measured: without it, models delete with an empty
        // new_string, which leaves a blank line and costs a repair round.
        for needle in [
            "i101:text",
            "d202-205",
            "r102",
            "inserts after line 101",
            "To delete lines use a 'd' op",
        ] {
            assert!(text.contains(needle), "{needle} missing from the ops schema");
        }
        assert!(
            ops["items"]["anyOf"].is_array(),
            "items must accept both forms"
        );
    }

    #[test]
    fn ops_rejects_conflicting_single_edit_fields() {
        // Plan b583528b: only a top-level old_string/new_string pair where
        // BOTH halves look like a real edit is genuinely ambiguous (which
        // edit did the model mean?); placeholder/whitespace/empty-half
        // filler is ignored instead — see
        // ops_with_placeholder_top_level_old_string_applies_the_ops.
        let mut args = batch_args("a.txt", vec![]);
        args.ops = Some(vec![json!("d1")]);
        args.old_string = "a".into();
        args.new_string = "b".into();
        let err = prepare_edit(&args, "a\n").unwrap_err().to_string();
        assert!(
            err.contains("ops is mutually exclusive with old_string"),
            "{err}"
        );
        assert!(err.contains("ambiguous"), "{err}");
    }

    #[tokio::test]
    async fn ops_with_placeholder_top_level_old_string_applies_the_ops() {
        // Plan b583528b regression: workers on Ollama-hosted models fill
        // every schema key (a strict-mode endpoint advertises a required
        // list that includes them all), emitting placeholder/whitespace
        // filler for the single-edit fields alongside a real ops array —
        // rejected with "ops is mutually exclusive with old_string"
        // (graphView69 failed twice on three consecutive such errors).
        // The ops must apply, and the result must carry a note that
        // teaches the model to leave those fields empty or null.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "ops": ["d1", {"old_string": "c", "new_string": "C"}],
                "old_string": "placeholder",
                "new_string": ""
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "b\nC\n"
        );
        assert!(
            result.output.contains("ignored"),
            "the ignore note must teach the model: {}",
            result.output
        );
        assert!(
            result.output.contains("old_string"),
            "the note names the ignored field: {}",
            result.output
        );

        // Whitespace-only filler — the other observed form — is treated
        // the same way.
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "ops": [{"old_string": "C", "new_string": "see"}],
                "old_string": "   ",
                "new_string": "   "
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "b\nsee\n"
        );
        assert!(
            result.output.contains("ignored"),
            "the whitespace filler gets the same note: {}",
            result.output
        );
    }

    #[test]
    fn ops_items_survive_strict_normalization() {
        // file_edit is a STRICT_TOOLS member: the polymorphic ops items must
        // normalize idempotently — both branches of the union stay, and the
        // anchor branch gets the strict treatment (required + no extras).
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let normalized = crate::provider::strict::normalize_for_strict(&tool.schema().parameters);
        let again = crate::provider::strict::normalize_for_strict(&normalized);
        assert_eq!(normalized, again, "strict normalization must be idempotent");
        let items = &normalized["properties"]["ops"]["items"];
        let branches = items["anyOf"].as_array().expect("the union must survive");
        assert_eq!(branches.len(), 2, "{items}");
        let anchor = branches
            .iter()
            .find(|b| b.get("properties").is_some())
            .expect("the anchor branch must survive");
        assert_eq!(anchor["additionalProperties"], json!(false));
        let required = anchor["required"]
            .as_array()
            .expect("required must be forced");
        assert!(required.contains(&json!("old_string")));
        assert!(required.contains(&json!("new_string")));
    }

    #[test]
    fn large_payload_note_covers_ops_payloads() {
        let big = "x".repeat(EMISSION_FRAGILITY_PAYLOAD_BYTES);
        let mut args = batch_args("a.txt", vec![]);
        args.ops = Some(vec![json!(format!("r1:{big}"))]);
        let note = large_payload_note(&args).expect("note at threshold for an op");
        assert!(note.contains("largest op"), "{note}");
        let mut args = batch_args("a.txt", vec![]);
        args.ops = Some(vec![json!({"old_string": big, "new_string": "y"})]);
        let note = large_payload_note(&args).expect("note at threshold for an anchor item");
        // Ops mode reports the largest element either way (string or object).
        assert!(note.contains("largest op"), "{note}");
        let mut args = batch_args("a.txt", vec![]);
        args.ops = Some(vec![json!("d1")]);
        assert!(large_payload_note(&args).is_none());
    }

    #[tokio::test]
    async fn multi_edit_batch_empty_anchor_is_contained_on_the_approval_path() {
        // Review H1: the approval path (approval_preview →
        // prepare_for_approval → prepare_edit) runs synchronously on the
        // agent-loop task — a panic there would unwind the session mid-turn.
        // The empty-anchor item must surface as "no preview" (the Err mapped
        // through .ok()), not a panic.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "content\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool.approval_preview(&json!({
            "path": "a.txt",
            "ops": [{"old_string": "", "new_string": "x"}]
        }));
        assert!(
            result.is_none(),
            "expected the rejected batch to produce no preview, got {result:?}"
        );
    }

    #[test]
    fn multi_edit_batch_emission_checks_are_per_item() {
        // Review L2: the line-scoped artifact checks run per item's
        // new_string — a sentinel-shaped item is rejected even when other
        // items join around it (the join used to escape the exact-match).
        let args = batch_args(
            "a.rs",
            vec![
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn a() {}".into(),
                    new_string: "placeholder".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn b() {}".into(),
                    new_string: "fn b2() {}".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
            ],
        );
        let err = prepare_edit(&args, "fn a() {}\nfn b() {}\n").unwrap_err();
        assert!(err.to_string().contains("sentinel-shaped"), "{}", err);

        // Boundary doc lines shared between adjacent items are adjacent in
        // the JOIN but not in the spliced result (a non-adjacent item sits
        // between them) — the batch is accepted (the join used to
        // false-positive the dup-doc-line check).
        let args = batch_args(
            "a.rs",
            vec![
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn a() {}".into(),
                    new_string: "fn a2() {}\n/// foo".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
                EditItem {
                    from_read: None, lines: None,
                    old_string: "fn c() {}".into(),
                    new_string: "/// foo\nfn c2() {}".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
            ],
        );
        let prepared = prepare_edit(&args, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
        assert!(
            prepared
                .new_content
                .contains("/// foo\nfn b() {}\n/// foo"),
            "{}",
            prepared.new_content
        );
    }

    // ---- escape-normalization fallback (backlog 838b6f4e C) ----

    /// The apostrophe trap: the file holds a JS-escaped \' where the needle
    /// has a plain ' — the escaped variant matches and the success output
    /// carries the NOTE (never silent).
    #[test]
    fn escape_fallback_file_escaped_needle_plain_matches_with_note() {
        let args = lit_args("a.txt", "it's here", "it was here", false);
        let prepared = prepare_edit(&args, "line\nit\\'s here\n").unwrap();
        assert_eq!(prepared.new_content, "line\nit was here\n");
        assert_eq!(prepared.notes.len(), 1, "notes: {:?}", prepared.notes);
        assert!(
            prepared.notes[0].contains("escape-normalization"),
            "note: {}",
            prepared.notes[0]
        );
    }

    /// The mirror direction: the needle carries the JS escape, the file is
    /// plain — the unescaped variant matches.
    #[test]
    fn escape_fallback_needle_escaped_file_plain_matches_with_note() {
        let args = lit_args("a.txt", "it\\'s here", "it was here", false);
        let prepared = prepare_edit(&args, "line\nit's here\n").unwrap();
        assert_eq!(prepared.new_content, "line\nit was here\n");
        assert_eq!(prepared.notes.len(), 1, "notes: {:?}", prepared.notes);
        assert!(
            prepared.notes[0].contains("escape-normalization"),
            "note: {}",
            prepared.notes[0]
        );
    }

    /// A whitespace-run difference matches automatically (fuzzy semantics
    /// applied on miss) with the NOTE — the opt-in flag is no longer the
    /// only route.
    #[test]
    fn whitespace_fallback_matches_with_note() {
        let args = lit_args("a.txt", "fn  foo()", "fn bar()", false);
        let prepared = prepare_edit(&args, "fn\tfoo()\n").unwrap();
        assert_eq!(prepared.new_content, "fn bar()\n");
        assert_eq!(prepared.notes.len(), 1, "notes: {:?}", prepared.notes);
        assert!(
            prepared.notes[0].contains("whitespace normalization"),
            "note: {}",
            prepared.notes[0]
        );
    }

    /// An exact match stays silent — the NOTE fires only on fallbacks.
    #[test]
    fn exact_match_carries_no_fallback_note() {
        let args = lit_args("a.txt", "it's here", "it was here", false);
        let prepared = prepare_edit(&args, "line\nit's here\n").unwrap();
        assert_eq!(prepared.new_content, "line\nit was here\n");
        assert!(prepared.notes.is_empty(), "notes: {:?}", prepared.notes);
    }

    /// A batch item's escape fallback gets a per-item NOTE naming the
    /// item's index.
    #[test]
    fn batch_item_escape_fallback_gets_per_item_note() {
        let args = batch_args(
            "a.txt",
            vec![
                EditItem {
                    from_read: None, lines: None,
                    old_string: "it's here".into(),
                    new_string: "it was here".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
                EditItem {
                    from_read: None, lines: None,
                    old_string: "plain".into(),
                    new_string: "PLAIN".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
            ],
        );
        let prepared = prepare_edit(&args, "it\\'s here\nplain\n").unwrap();
        assert_eq!(prepared.new_content, "it was here\nPLAIN\n");
        assert_eq!(prepared.notes.len(), 1, "notes: {:?}", prepared.notes);
        assert!(
            prepared.notes[0].contains("edit 1/2"),
            "note: {}",
            prepared.notes[0]
        );
        assert!(
            prepared.notes[0].contains("escape-normalization"),
            "note: {}",
            prepared.notes[0]
        );
    }

    /// End to end: the fallback NOTE rides the tool's success output.
    #[tokio::test]
    async fn escape_fallback_note_rides_the_success_output() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "it\\'s here\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({
                "path": "a.txt",
                "old_string": "it's here",
                "new_string": "it was here",
            }))
            .await;
        assert!(result.success, "output: {}", result.output);
        assert!(
            result.output.contains("escape-normalization"),
            "the fallback must be visible: {}",
            result.output
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "it was here\n"
        );
    }

    /// The miss error carries the first-difference pointer (backlog
    /// 838b6f4e D): a near-miss anchor reports how far it matched and
    /// where the file diverges — appended to the drift nudge, never
    /// replacing it.
    #[test]
    fn miss_error_carries_first_difference_pointer() {
        let args = lit_args("a.txt", "let placeholder_count = 1;", "X", false);
        let err = prepare_edit(&args, "let placeholder_count = 2;\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("Re-read the file"), "nudge intact: {err}");
        assert!(err.contains("matched 24/26 chars"), "pointer: {err}");
        assert!(err.contains("first difference at char 25"), "position: {err}");
        assert!(err.contains("file has '2"), "file side: {err}");
        assert!(err.contains("you sent '1"), "needle side: {err}");
    }

    /// HIGH 1 (review 2026-09-19, plan 04a195de): OpenAI's strict-mode
    /// JSON-Schema subset rejects `minItems`/`maxItems` outright — a 400
    /// on the whole tools array — and file_edit is a STRICT_TOOLS member
    /// whose schema `normalize_for_strict` passes through verbatim (it
    /// only widens types and forces required/additionalProperties). The
    /// advertised schema must therefore stay inside the supported set.
    #[test]
    fn advertised_schema_carries_no_strict_unsupported_keywords() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let schema = serde_json::to_value(tool.schema()).unwrap();
        assert_no_unsupported_keywords(&schema);
    }

    /// Recursive walker for the strict-legality check: no `minItems`/
    /// `maxItems` object keys anywhere in the schema (description strings
    /// may mention them; only keys are checked).
    fn assert_no_unsupported_keywords(value: &serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for key in map.keys() {
                    assert!(
                        key != "minItems" && key != "maxItems",
                        "strict-mode-unsupported keyword '{key}' in the advertised schema"
                    );
                }
                for v in map.values() {
                    assert_no_unsupported_keywords(v);
                }
            }
            serde_json::Value::Array(items) => {
                for v in items {
                    assert_no_unsupported_keywords(v);
                }
            }
            _ => {}
        }
    }

    /// LOW 2 (review 2026-09-19): a batch item with old_string ==
    /// new_string — the observed incident shape — is rejected pre-write
    /// (the file is never touched) with the exact no-op message naming
    /// the item.
    #[test]
    fn batch_no_op_item_rejected_with_clear_message() {
        let args = batch_args(
            "a.txt",
            vec![
                EditItem {
                    from_read: None, lines: None,
                    old_string: "keep".into(),
                    new_string: "KEEP".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
                EditItem {
                    from_read: None, lines: None,
                    old_string: "same".into(),
                    new_string: "same".into(),
                    count: None,
                    fuzzy_whitespace: None,
                },
            ],
        );
        let err = prepare_edit(&args, "keep\nsame\n").unwrap_err().to_string();
        assert!(
            err.contains("no-op edit: edit 2/2 has old_string == new_string"),
            "msg: {err}"
        );
    }

    /// LOW 5 (review 2026-09-19): a variant match whose replacement equals
    /// the matched text reports "produced no change", not "not found".
    #[test]
    fn variant_match_no_change_reports_no_change_not_not_found() {
        let args = lit_args("a.txt", "it's", "it\\'s", false);
        let err = prepare_edit(&args, "it\\'s\n").unwrap_err().to_string();
        assert!(err.contains("produced no change"), "msg: {err}");
        assert!(
            !err.contains("old_string not found in file"),
            "the anchor WAS found (via the escaped variant): {err}"
        );
    }
}
