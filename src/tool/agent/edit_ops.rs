// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `edit_ops` — the shared op engine for anchor and line-targeted edits.
//!
//! Home of the machinery both `file_edit` and `multi_edit` share: the
//! EOL-agnostic literal match/splice core (with the escape-normalization
//! fallbacks and near-miss diagnostics), the emission-artifact validators
//! (a growing delimiter balance is attributed to the exact op(s) that caused
//! it, and the whole family can be opted out per call via `artifact_check`),
//! and the unified-diff helper. An anchor edit behaves identically whichever
//! tool carries it, because both route through here.

use std::path::Path;

use serde::{Deserialize, Serialize};
use similar::{DiffTag, TextDiff};

use crate::agent::steering_stats::EDIT_STALE_READ_MARK;
use crate::error::Result;
use crate::tool::agent::line_endings::{
    denormalize_literal_newlines, detect_line_ending, normalize_line_endings,
};

/// One anchor edit in an ops array (file_edit's `ops` field, plan be16ea36
/// step 4): replace `old_string` with `new_string` — `count` widens the match
/// to the first N occurrences (default 1; required when the anchor matches
/// more than once), `fuzzy_whitespace` enables whitespace-tolerant matching
/// for THIS item (default: the array-level `fuzzy_whitespace`).
///
/// The read-reference form (backlog 3fdc605f, plan 5a21fc8f) is the
/// alternative anchor: `from_read` cites the read-receipt id a prior
/// read_files call minted and `lines` is `[start, end]` (1-indexed,
/// inclusive) — the executor validates the CURRENT file bytes at those
/// lines against the receipt server-side (drift hard-fails with a
/// fresh-read steer), so the verbatim `old_string` never needs to live
/// in the model's context. Exactly one form per item: `old_string` or
/// `from_read` + `lines`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EditItem {
    /// The exact text to find (EOL-agnostic matching, as in single mode).
    /// Empty in the read-reference form (`from_read` set). An explicit null
    /// means absent: the advertised schema makes models send every field.
    #[serde(default, deserialize_with = "crate::tool::null_to_default")]
    pub old_string: String,
    /// The replacement text.
    pub new_string: String,
    /// Replace at most N occurrences of this item's `old_string` (default 1).
    #[serde(default)]
    pub count: Option<usize>,
    /// Whitespace-tolerant matching for this item (default: the array-level
    /// `fuzzy_whitespace`).
    #[serde(default)]
    pub fuzzy_whitespace: Option<bool>,
    /// The read-reference form (backlog 3fdc605f): the read-receipt id a
    /// prior read_files call minted — mutually exclusive with
    /// `old_string`.
    #[serde(default)]
    pub from_read: Option<String>,
    /// The read-reference form's line range `[start, end]` (1-indexed,
    /// inclusive) — required with `from_read`, ignored without it.
    #[serde(default)]
    pub lines: Option<Vec<usize>>,
}

/// Compute the unified diff between old and new content.
pub fn compute_diff(path: &str, old: &str, new: &str) -> String {
    let diff = TextDiff::from_lines(old, new);
    let mut out = String::new();
    out.push_str(&format!("--- {path}\n+++ {path}\n"));
    for hunk in diff.unified_diff().context_radius(3).iter_hunks() {
        out.push_str(&hunk.to_string());
    }
    out
}

/// The fresh-read nudge appended to drift-class edit failures (backlog
/// 714196da): the content has drifted from the agent's last read, so the
/// error steers to a re-read instead of inviting a blind retry from memory.
/// The "Re-read the file" substring is the EditStaleRead steering marker
/// ([`crate::agent::steering_stats`]) — part of the output contract; the
/// dispatch funnel's stale-read gate counts and intercepts on it. The tail is
/// one line: the error text IS the result output's first line, the marker
/// surface.
pub(crate) fn with_fresh_read_nudge(msg: impl std::fmt::Display) -> crate::error::Error {
    crate::error::Error::NotFound(fresh_read_nudge_text(msg))
}

/// The nudge's own text — no error-class prefix — so a caller that has to
/// append after the marker line (the current-text excerpt, plan f89fd63d
/// step 3) rebuilds the exact same first line instead of wrapping the
/// nudge's Display and doubling the `not found: ` prefix.
fn fresh_read_nudge_text(msg: impl std::fmt::Display) -> String {
    format!(
        "{msg} — the content has likely drifted from your last read. \
         {EDIT_STALE_READ_MARK} (read_files, this exact path) and retry with the \
         exact current text; do not edit without a fresh read."
    )
}

/// Extensions treated as code files for the markdown-heading artifact check
/// (backlog e8b39d72 H2): a '## ' line start inside these is an emission
/// artifact, not a markdown heading. Markdown files (.md) are excluded by
/// design.
const ARTIFACT_CHECK_EXTENSIONS: [&str; 6] = ["rs", "ts", "tsx", "js", "json", "toml"];

/// Backlog e8b39d72 H2: pre-write structural validation of a prepared edit —
/// rejects the emission-decay artifact classes observed in the 2026-12-20
/// incident (see .coding/knowledge/bug/2026-12-20-code-bearing-tool-payload-
/// emissions-degrade-unde.md) BEFORE the edit is applied:
///
/// - markdown-heading lines ('## ' at a line start) inside non-markdown code
///   files (Rust has no markdown headings — the '///' → '##' mangling
///   artifact),
/// - sentinel whole-values (the replacement being exactly 'unused' /
///   'placeholder' — the fragment-replacement artifact),
/// - adjacent byte-identical doc-comment lines ('///'/'//!' — the
///   duplication artifact),
/// - a delimiter-balance smoke-parse for `.rs` files (the truncation
///   artifact; the scoped lexer skips strings, raw strings, chars, and
///   comments so legit brace-bearing literals cannot false-positive).
///
/// These are EMISSION-ARTIFACT rejections, deliberately NOT the drift-class
/// stale-read failure ([`with_fresh_read_nudge`]/`EditStaleRead`): a re-read
/// cannot fix a corrupted emission, so the error steers to re-emit (smaller
/// fragments / `file_write`) instead.
pub(crate) fn validate_emission_artifacts(
    path: &str,
    content: &str,
    new_string: &str,
    new_content: &str,
) -> crate::error::Result<()> {
    validate_emission_artifacts_lines(path, new_string)?;
    validate_emission_artifacts_braces(path, content, new_content)
}

/// The line-scoped emission-artifact checks — (a) markdown-heading lines
/// inside non-markdown code files, (b) sentinel whole-values, (c) adjacent
/// byte-identical doc-comment lines — scoped to ONE replacement text. The
/// single paths run these on the one replacement; the batch path runs them
/// PER ITEM (review L2: the items' join would weaken the sentinel
/// exact-match — a longer join escapes it — and false-positive the
/// dup-doc-line check across item boundaries, whose boundary lines are
/// adjacent in the join but not in the spliced result).
pub(crate) fn validate_emission_artifacts_lines(
    path: &str,
    new_string: &str,
) -> crate::error::Result<()> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let code_file = ARTIFACT_CHECK_EXTENSIONS.contains(&ext.as_str());

    // (a) Markdown-heading lines inside non-markdown code files.
    if code_file {
        for (n, line) in new_string.lines().enumerate() {
            if line.starts_with("## ") {
                return Err(artifact_rejection(format!(
                    "markdown-heading line at new_string line {}: '{line}' — \
                     this is the '///' → '##' mangling artifact; this file type \
                     has no markdown headings",
                    n + 1
                )));
            }
        }
    }

    // (b) Sentinel whole-values: the trimmed replacement is EXACTLY one of
    // the observed placeholder tokens (the fragment-replacement artifact).
    let trimmed = new_string.trim();
    if trimmed == "unused" || trimmed == "placeholder" {
        return Err(artifact_rejection(format!(
            "sentinel-shaped replacement value '{trimmed}' — the \
             fragment-replacement artifact: a real replacement must carry code"
        )));
    }

    // (c) Adjacent byte-identical doc-comment lines (the duplication
    // artifact).
    let lines: Vec<&str> = new_string.lines().collect();
    for pair in lines.windows(2) {
        if pair[0] == pair[1]
            && !pair[0].trim().is_empty()
            && (pair[0].starts_with("///") || pair[0].starts_with("//!"))
        {
            return Err(artifact_rejection(format!(
                "duplicated adjacent doc line: '{}' appears twice back-to-back \
                 — the duplication artifact",
                pair[0]
            )));
        }
    }
    Ok(())
}

/// The delimiter-balance emission-artifact check (d) — delta-scoped to
/// (content, new_content), `.rs` only. The batch path runs the attribution
/// variant ONCE on the combined result (the delta's right scope); truncation
/// leaves unbalanced braces, and a file that was unbalanced before the edit
/// is not this edit's fault. The rejection reports the deficit's before →
/// after numbers (backlog 08d2125d).
pub(crate) fn validate_emission_artifacts_braces(
    path: &str,
    content: &str,
    new_content: &str,
) -> crate::error::Result<()> {
    if checks_brace_balance(path) {
        let before = rust_brace_deficit(content);
        let after = rust_brace_deficit(new_content);
        if after > before {
            return Err(artifact_rejection(brace_growth_detail(before, after, &[])));
        }
    }
    Ok(())
}

/// The actionable detail for a delimiter-deficit growth (backlog 08d2125d):
/// the before → after numbers, the op(s) that grew the deficit (empty for the
/// single-path callers — one replacement, no op indices), and the remedy.
fn brace_growth_detail(before: usize, after: usize, offenders: &[String]) -> String {
    // `rust_brace_deficit` bails to `usize::MAX` on an unterminated raw
    // string — name that cause instead of printing the sentinel (review note).
    let mut detail = if after == usize::MAX {
        "unbalanced delimiters after the edit — the brace/bracket/paren \
         deficit grew and the file ends inside an unterminated raw string"
            .to_string()
    } else {
        format!(
            "unbalanced delimiters after the edit — the brace/bracket/paren \
             deficit grew by {} ({before} → {after})",
            after.saturating_sub(before)
        )
    };
    if !offenders.is_empty() {
        const NAMED: usize = 3;
        detail.push_str(&format!(
            "; {}",
            offenders
                .iter()
                .take(NAMED)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
        if offenders.len() > NAMED {
            detail.push_str(&format!(" (+{} more ops grow it)", offenders.len() - NAMED));
        }
        detail.push_str(
            " — rebalance each named op in the SAME call (pair it with its \
             compensating op), or split the array; set artifact_check:false \
             when you have verified the result yourself (cargo check / \
             rustfmt --check)",
        );
    }
    if offenders.is_empty() {
        // The single-path shape (no op indices): the truncation claim fits a
        // lone replacement.
        detail.push_str(" — the truncation artifact: the payload was cut off");
    } else {
        // The named-op shape is ALSO the deliberate-restructure case the
        // escape hatch exists for — asserting truncation here would be false
        // (review LOW-1).
        detail.push_str(" — either a truncated payload or a deliberately unbalanced restructure");
    }
    detail
}

/// A short one-line label for one op in an attribution message: the compact
/// op's raw text, or the anchor's old_string excerpt.
fn op_label(op: Option<&EditOp>) -> String {
    match op {
        Some(EditOp::Line(l)) => format!("'{}'", anchor_excerpt(&l.raw)),
        Some(EditOp::Anchor(a)) => format!("anchor '{}'", anchor_excerpt(&a.old_string)),
        Some(EditOp::ReadCite(c)) => format!("'{}'", anchor_excerpt(&c.raw)),
        None => "unknown op".to_string(),
    }
}

/// The batch path's brace-delta guard: reject a combined deficit growth and
/// name the exact op(s) that caused it (backlog 08d2125d). `trail[i]` is the
/// deficit after the i-th op (`trail[0]` = before the array) — the exact
/// running balance, so attribution never guesses from op fragments (a
/// fragment's own count is wrong when a closer closes an earlier opener).
fn validate_ops_brace_delta(
    path: &str,
    trail: &[usize],
    ops: &[EditOp],
) -> crate::error::Result<()> {
    if !checks_brace_balance(path) || trail.len() < 2 {
        return Ok(());
    }
    let before = trail[0];
    let after = trail[trail.len() - 1];
    if after <= before {
        return Ok(());
    }
    let offenders: Vec<String> = trail
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[1] > pair[0])
        .map(|(idx, pair)| {
            // A step into `usize::MAX` (an unterminated raw string) has no
            // printable delta — say so instead of printing the sentinel
            // (review note).
            let delta = if pair[1] == usize::MAX {
                "an unbounded amount".to_string()
            } else {
                format!("+{}", pair[1] - pair[0])
            };
            format!("ops[{idx}] ({}) grows it by {delta}", op_label(ops.get(idx)))
        })
        .collect();
    Err(artifact_rejection(brace_growth_detail(
        before, after, &offenders,
    )))
}

/// The emission-artifact rejection error (backlog e8b39d72 H2): deliberately
/// NOT the drift-class stale-read failure — a re-read cannot fix a corrupted
/// emission, so the message steers to re-emit (smaller fragments / file_write
/// full-file replacement) instead, and is deliberately NOT counted by the
/// EditStaleRead steering marker.
fn artifact_rejection(detail: impl std::fmt::Display) -> crate::error::Error {
    crate::error::Error::InvalidInput(format!(
        "edit rejected: emission artifact detected ({detail}) — the payload \
         looks corrupted (model emission decay; see \
         .coding/knowledge/bug/2026-12-20-code-bearing-tool-payload-emissions-\
         degrade-unde.md). Do not blind-retry: re-emit carefully in SMALLER \
         fragments, or use file_write for full-file replacement. (This is not \
         a content-drift failure — a re-read will not help.)"
    ))
}

/// The net unbalance of braces/brackets/parens in `source` — a minimal Rust
/// lexer: skips `//` and (nestable) `/* */` comments, plain strings with
/// escapes, `r"..."`/`r#"..."#` raw strings (any `#` count), and
/// `'c'`/`'\\x'`/`'\\u{..}'` char literals; lifetimes/labels do not open a
/// char context. Returns the count of unclosed openers plus mismatched
/// closers (0 = balanced; `usize::MAX` = an unterminated raw string).
fn rust_brace_deficit(source: &str) -> usize {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<u8> = Vec::new();
    let mut deficit = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                let mut depth = 1usize;
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'\'' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\'' {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                } else if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
                    i += 3;
                } else {
                    i += 1;
                    while i < bytes.len()
                        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                }
            }
            b'r'
                if i + 1 < bytes.len()
                    && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#') =>
            {
                let mut hashes = 0usize;
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'"' {
                    let mut closing = Vec::with_capacity(hashes + 1);
                    closing.push(b'"');
                    closing.resize(closing.len() + hashes, b'#');
                    match source[j + 1..].find(std::str::from_utf8(&closing).expect("ascii")) {
                        Some(pos) => i = j + 1 + pos + closing.len(),
                        None => return usize::MAX,
                    }
                } else {
                    i += 1;
                    while i < bytes.len()
                        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                }
            }
            b'{' | b'[' | b'(' => {
                stack.push(bytes[i]);
                i += 1;
            }
            b'}' | b']' | b')' => {
                let open = match bytes[i] {
                    b'}' => b'{',
                    b']' => b'[',
                    _ => b'(',
                };
                match stack.pop() {
                    Some(c) if c == open => {}
                    _ => deficit += 1,
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    deficit + stack.len()
}

/// Whether the brace/bracket/paren deficit guard applies to `path` — the
/// `.rs`-only scope shared by the single-path and batch validators.
fn checks_brace_balance(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .eq_ignore_ascii_case("rs")
}

/// Normalize whitespace for fuzzy matching: strip trailing whitespace from
/// each line and collapse runs of ASCII whitespace (space/tab) within a line
/// to a single space. Newlines are preserved (line-ending normalization
/// already happened upstream via `normalize_line_endings`). This lets a
/// caller's `old_string` match despite tab-vs-space or extra-space
/// differences — the *match* is fuzzy, but the replacement is spliced into
/// the original content verbatim.
///
/// Returns the normalized string AND, for each byte of the normalized string,
/// the byte offset it came from in the original (used to map a normalized
/// match range back to original byte offsets for the verbatim splice). For a
/// collapsed whitespace run, the emitted space is tagged with the offset of
/// the *first* byte of the run.
pub(crate) fn normalize_ws_with_offsets(s: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(s.len());
    let mut offsets: Vec<usize> = Vec::with_capacity(s.len());
    let mut abs = 0usize; // running absolute byte offset in `s`
    for line in s.split_inclusive('\n') {
        let line_len = line.len();
        let (body, has_nl) = match line.strip_suffix('\n') {
            Some(b) => (b, true),
            None => (line, false),
        };
        let body_start = abs;
        // Collapse runs of ASCII whitespace within the line to a single space.
        let mut in_ws = false;
        for (rel_off, ch) in body.char_indices() {
            let byte_off = body_start + rel_off;
            if ch == ' ' || ch == '\t' {
                if !in_ws {
                    out.push(' ');
                    offsets.push(byte_off);
                    in_ws = true;
                }
                // else: part of the run — skip (not emitted).
            } else {
                // Push one offset entry PER BYTE of the emitted char, so the
                // offset map stays aligned with `out` at the byte level (a
                // multi-byte char like é contributes multiple bytes to `out`
                // but is one char — without this, the map would be too short
                // and byte-index lookups would misalign).
                out.push(ch);
                for _ in 0..ch.len_utf8() {
                    offsets.push(byte_off);
                }
                in_ws = false;
            }
        }
        // Strip trailing whitespace: if the last emitted char is a space (from
        // a collapse), remove it and its offset.
        if out.ends_with(' ') {
            out.pop();
            offsets.pop();
        }
        // Emit the newline (if any), tagged with its absolute offset.
        if has_nl {
            let nl_off = body_start + body.len();
            out.push('\n');
            offsets.push(nl_off);
        }
        abs += line_len;
    }
    (out, offsets)
}

/// Find `needle` in `haystack` using whitespace-normalized comparison, and
/// return the byte range `(start, end)` of the match in the **original**
/// `haystack` (not the normalized one). This lets us locate a match despite
/// whitespace differences while splicing the replacement into the original
/// content (preserving the file's exact surrounding whitespace).
///
/// Returns `None` if the normalized needle is not found. The first match is
/// returned; callers loop for `count`/`replace_all`.
///
/// The match region covers the original bytes that the normalized needle
/// "represents": internal whitespace (e.g. a tab between two words) is
/// included (it was collapsed to a space in the normalized view), but
/// trailing whitespace stripped during normalization is NOT included — it
/// stays in the file, untouched, outside the splice.
pub(crate) fn fuzzy_find(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    let (norm_hay, hay_offsets) = normalize_ws_with_offsets(haystack);
    let (norm_needle, _) = normalize_ws_with_offsets(needle);
    if norm_needle.is_empty() {
        return None;
    }
    let n_start = norm_hay.find(&norm_needle)?;
    let n_end = n_start + norm_needle.len();

    // Map the normalized match range back to original byte offsets. The start
    // is the original offset of the first matched normalized byte.
    let orig_start = *hay_offsets.get(n_start)?;

    // The end is the byte immediately AFTER the last matched normalized
    // byte's original char. We use the last match byte (n_end-1), NOT the next
    // normalized byte (n_end), because trailing whitespace stripped during
    // normalization sits between them — using n_end would wrongly consume it.
    // The offset map is byte-aligned (one entry per normalized byte, with
    // multi-byte chars repeating their offset), so hay_offsets[n_end-1] is the
    // original offset of the last matched byte; adding that char's UTF-8 length
    // gives the exclusive end bound.
    let last_orig_off = *hay_offsets.get(n_end - 1)?;
    let char_len = haystack[last_orig_off..]
        .chars()
        .next()
        .map_or(1, |c| c.len_utf8());
    let orig_end = last_orig_off + char_len;
    Some((orig_start, orig_end))
}

/// How a literal anchor was matched (backlog 838b6f4e C): exactly, or via
/// one of the fallbacks that absorb the observed apostrophe trap — a
/// transport that JS-escapes quotes in the agent's view of the file (or
/// the reverse) used to hard-fail byte-exact matching. The non-Exact
/// origins ride the success output as a NOTE so a fallback is never
/// silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchOrigin {
    Exact,
    /// The needle carried JS escapes (\' → ') the file does not.
    Unescaped,
    /// The file carries JS escapes the needle does not (' → \').
    Escaped,
    /// Whitespace runs differ — fuzzy semantics applied automatically.
    WhitespaceNormalized,
}

impl MatchOrigin {
    /// The success-output NOTE for this origin (None for Exact — an exact
    /// match is the silent default).
    pub(crate) fn note(self) -> Option<&'static str> {
        match self {
            MatchOrigin::Exact => None,
            MatchOrigin::Unescaped => Some(
                "NOTE: matched via escape-normalization — old_string carried \
                 JS-escaped quotes (\\') the file does not; the unescaped \
                 variant was applied",
            ),
            MatchOrigin::Escaped => Some(
                "NOTE: matched via escape-normalization — the file carries \
                 JS-escaped quotes (\\') where old_string has plain ones; the \
                 escaped variant was applied",
            ),
            MatchOrigin::WhitespaceNormalized => Some(
                "NOTE: matched via whitespace normalization — runs of \
                 spaces/tabs differ between old_string and the file; fuzzy \
                 semantics were applied automatically",
            ),
        }
    }
}

/// Unescape the JS quote escapes (backlog 838b6f4e C): `\'` → `'` and
/// `\\` → `\`. Conservative — any other backslash sequence passes through
/// untouched (a literal `\d` stays `\d`).
fn unescape_js(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('\'') | Some('\\') => {
                    out.push(chars.next().expect("peeked"));
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The mirror direction: `'` → `\'` and `\` → `\\`.
fn escape_js(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out
}

/// Escape a short display snippet for the near-miss diagnostic (backlog
/// 838b6f4e D): newlines, tabs, and carriage returns become their escapes
/// so the message stays on one line.
fn escape_display(s: &str) -> String {
    s.replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
}

/// Minimum shared prefix (chars) for a near-miss position to be worth
/// reporting — below it the "closest" match is noise.
const MIN_NEAR_MISS_PREFIX: usize = 8;

/// The best shared-prefix position of `needle` in `hay`, in char
/// coordinates: `(start, matched_chars)`. None when nothing reaches
/// [`MIN_NEAR_MISS_PREFIX`]. Shared by the first-difference diagnostic and
/// the current-text excerpt (plan f89fd63d step 3) so both name the same
/// place.
fn near_miss_position(hay: &[char], needle: &[char]) -> Option<(usize, usize)> {
    if needle.len() < MIN_NEAR_MISS_PREFIX {
        return None;
    }
    // Work budget (review L3): bound the worst case — long runs of the
    // needle's first char (minified/generated content) times a long
    // needle would otherwise degrade to unbounded O(n·m) on the blocking
    // pool. Bail past the budget and report the best found so far.
    const MAX_COMPARED: usize = 10_000_000;
    let mut compared = 0usize;
    let mut best_start = usize::MAX;
    let mut best_len = 0usize;
    'scan: for start in 0..hay.len() {
        if hay[start] != needle[0] {
            continue;
        }
        let mut len = 0usize;
        while start + len < hay.len() && len < needle.len() && hay[start + len] == needle[len] {
            len += 1;
            compared += 1;
            if compared > MAX_COMPARED {
                break 'scan;
            }
        }
        if len > best_len {
            best_len = len;
            best_start = start;
        }
    }
    if best_len < MIN_NEAR_MISS_PREFIX {
        return None;
    }
    Some((best_start, best_len))
}

/// The excerpt header a drift-class miss carries when it served the current
/// text near the closest match (plan f89fd63d step 3). One constant for the
/// emitter and the dispatch funnel's detector, so the two cannot drift.
pub(crate) const NEAR_MISS_EXCERPT_MARK: &str = "Current text near the closest match (lines";

/// The first-difference miss diagnostic (backlog 838b6f4e D): on a genuine
/// literal miss, find the position in the LF-projected content sharing the
/// longest common prefix with the needle (>= 8 chars) and report how far it
/// matched and where the two diverge — turning a blind retry loop into a
/// one-shot fix. Returns None when no position shares the threshold prefix
/// (nothing useful to say). Char-based (not bytes) so the reported position
/// and snippets are display-accurate.
pub(crate) fn near_miss_diagnostic(content: &str, old_string: &str) -> Option<String> {
    let (content_lf, _) = normalize_lf_with_offsets(content);
    let needle: Vec<char> = normalize_line_endings(old_string, "\n").chars().collect();
    let hay: Vec<char> = content_lf.chars().collect();
    let (best_start, best_len) = near_miss_position(&hay, &needle)?;
    let file_next: String = hay[best_start + best_len..].iter().take(4).collect();
    let sent_next: String = needle[best_len..].iter().take(4).collect();
    Some(format!(
        "near-miss: matched {}/{} chars; first difference at char {}: file \
         has '{}', you sent '{}'",
        best_len,
        needle.len(),
        best_len + 1,
        escape_display(&file_next),
        escape_display(&sent_next)
    ))
}

/// The current text near the closest match, served as a fresh read receipt
/// (plan f89fd63d step 3): on a literal miss with a near-miss position, hand
/// back the numbered lines around it — `read_files`' own format — plus a
/// receipt minted over exactly those lines, so a corrected retry can cite
/// them with no full re-read. `content` must be the bytes on disk (the
/// pre-call content), because the receipt's per-line hashes are checked
/// against them; `validated_path` must be the sandbox-validated path the
/// reader mints under, or a later cite fails the receipt's path check.
///
/// The window is three lines of context on each side of the best match plus
/// the needle's own line span, capped at 40 lines: past that the window
/// re-centres on the first-difference line (the line where the sent text
/// diverges), which is the line a retry has to change.
pub(crate) fn near_miss_excerpt(
    validated_path: &Path,
    content: &str,
    old_string: &str,
) -> Option<String> {
    const CONTEXT_LINES: usize = 3;
    const MAX_EXCERPT_LINES: usize = 40;
    let (content_lf, offsets) = normalize_lf_with_offsets(content);
    let hay: Vec<char> = content_lf.chars().collect();
    let needle: Vec<char> = normalize_line_endings(old_string, "\n").chars().collect();
    let (best_start, best_len) = near_miss_position(&hay, &needle)?;
    let lines: Vec<&str> = content.lines().collect();
    let last = lines.len();
    if last == 0 {
        return None;
    }
    // 1-indexed line of a projection position, in the SAME frame the served
    // lines use: `content.lines()` splits on '\n' only, while the projection
    // also turns a lone '\r' into '\n'. Counting the projection's newlines
    // would overstate the line on CR-only or stray-'\r' content, push the
    // window past the last line and make `end - first + 1` underflow — so map
    // the position back to the original bytes through `offsets` and count the
    // real newlines there.
    let char_bytes: Vec<usize> = content_lf.char_indices().map(|(b, _)| b).collect();
    let line_of = |projection_char: usize| -> Option<usize> {
        let projection_byte = if projection_char == hay.len() {
            content_lf.len()
        } else {
            *char_bytes.get(projection_char)?
        };
        let source_byte = if projection_byte == content_lf.len() {
            content.len()
        } else {
            *offsets.get(projection_byte)?
        };
        if source_byte > content.len() || !content.is_char_boundary(source_byte) {
            return None;
        }
        Some(
            content.as_bytes()[..source_byte]
                .iter()
                .filter(|b| **b == b'\n')
                .count()
                + 1,
        )
    };
    // A position that cannot be mapped into the served frame yields no
    // excerpt: better none than a window in the wrong coordinates.
    let match_line = line_of(best_start)?;
    let diff_line = line_of(best_start + best_len)?;
    let needle_lines = needle.iter().filter(|c| **c == '\n').count() + 1;
    let mut first = match_line.saturating_sub(CONTEXT_LINES).max(1);
    let mut end = match_line
        .saturating_add(needle_lines)
        .saturating_add(CONTEXT_LINES)
        .min(last);
    if first > end {
        return None;
    }
    if end - first + 1 > MAX_EXCERPT_LINES {
        // Too wide: 40 lines centred on the first-difference line, clamped
        // into the file so the window is always exactly 40 when it can be.
        let centre = diff_line.clamp(1, last);
        first = centre.saturating_sub(MAX_EXCERPT_LINES / 2).max(1);
        end = first.saturating_add(MAX_EXCERPT_LINES - 1).min(last);
        first = end.saturating_sub(MAX_EXCERPT_LINES - 1).max(1);
    }
    let served: Vec<&str> = lines[first - 1..end].to_vec();
    let receipt = crate::tool::agent::read_registry::mint(
        validated_path.to_path_buf(),
        first,
        &served,
    );
    let mut out = format!(
        "{NEAR_MISS_EXCERPT_MARK} {first}-{end}, read receipt {receipt} — cite it with \
         from_read and lines):"
    );
    for (offset, line) in served.iter().enumerate() {
        out.push('\n');
        out.push_str(&crate::tool::agent::read_files::numbered_line(
            first + offset,
            line,
        ));
    }
    Some(out)
}

/// The drift-class error for a literal miss: the fresh-read nudge (whose
/// single line carries the `EditStaleRead` marker) with, after that line and
/// never inside it, the current text near the closest match when there is
/// one (plan f89fd63d step 3). None of the near-miss diagnostics change —
/// the excerpt is appended.
pub(crate) fn drift_error_with_excerpt(
    msg: impl std::fmt::Display,
    validated_path: &Path,
    content: &str,
    old_string: &str,
) -> crate::error::Error {
    match near_miss_excerpt(validated_path, content, old_string) {
        // Same Error class and the same single-line prefix as
        // [`with_fresh_read_nudge`]; the excerpt goes AFTER that line.
        Some(excerpt) => crate::error::Error::NotFound(format!(
            "{}\n{excerpt}",
            fresh_read_nudge_text(msg)
        )),
        None => with_fresh_read_nudge(msg),
    }
}

/// Resolve the effective needle for a literal match (backlog 838b6f4e C):
/// the exact LF-normalized needle when it occurs in the content; on a
/// miss, the unescaped variant, then the escaped variant, then
/// whitespace-normalized matching (when not already fuzzy). Returns the
/// needle to splice with and how it was chosen — a miss everywhere
/// returns the original needle with `Exact` (the callers report the miss;
/// `Exact`'s absent NOTE keeps that path unchanged).
pub(crate) fn resolve_match_variant(
    content_lf: &str,
    old_lf: &str,
    fuzzy: bool,
) -> (String, MatchOrigin) {
    if content_lf.contains(old_lf) {
        return (old_lf.to_string(), MatchOrigin::Exact);
    }
    let unescaped = unescape_js(old_lf);
    if unescaped != old_lf && content_lf.contains(&unescaped) {
        return (unescaped, MatchOrigin::Unescaped);
    }
    let escaped = escape_js(old_lf);
    if escaped != old_lf && content_lf.contains(&escaped) {
        return (escaped, MatchOrigin::Escaped);
    }
    if !fuzzy && fuzzy_find(content_lf, old_lf).is_some() {
        return (old_lf.to_string(), MatchOrigin::WhitespaceNormalized);
    }
    (old_lf.to_string(), MatchOrigin::Exact)
}

/// The literal splice's outcome (backlog 838b6f4e C): the new content plus
/// how the anchor was matched — the non-Exact origins become success-output
/// NOTEs.
pub(crate) struct SpliceOutcome {
    pub(crate) new_content: String,
    pub(crate) origin: MatchOrigin,
}

/// The literal edit's matching+splicing core, shared by the single-edit path
/// and the multi-edit batch (plan be16ea36 step 4): EOL-agnostic matching on
/// BOTH sides (the content is projected to LF with a byte-offset map back to
/// the original; the needle is normalized to LF), then `new_string` —
/// re-emitted in the file's detected (majority) ending style — is spliced
/// into the ORIGINAL bytes at the mapped offsets, at most `limit`
/// non-overlapping matches (fuzzy-whitespace matching when `fuzzy`). On an
/// exact miss, the escape-normalization fallbacks are tried first
/// (backlog 838b6f4e C — see [`resolve_match_variant`]); the chosen
/// origin rides the outcome for the success NOTE. Returns `None` when the
/// anchor matches nothing (after the fallbacks). Deliberately NO emission
/// validation and NO diff here: the single path adds both for its one edit,
/// while the batch path validates the COMBINED result once (a legitimate
/// two-step batch can be temporarily unbalanced mid-batch) and emits one
/// combined diff.
pub(crate) fn literal_splice(
    content: &str,
    old_string: &str,
    new_string: &str,
    fuzzy: bool,
    limit: usize,
) -> Result<Option<SpliceOutcome>> {
    let le = detect_line_ending(content);
    let new_string = denormalize_literal_newlines(&normalize_line_endings(new_string, le));
    // Matching happens in LF space on BOTH sides — an ending-style difference
    // between the needle and the file can never cause a miss.
    let old_lf = normalize_line_endings(old_string, "\n");
    let new_lf = normalize_line_endings(&new_string, "\n");

    if old_lf == new_lf {
        return Err(crate::error::Error::InvalidInput(
            "old_string and new_string are identical".into(),
        ));
    }
    // In fuzzy mode, also reject when old/new differ only in whitespace —
    // they'd normalize to the same string and the edit would be a no-op
    // (or, worse, replace a region with whitespace-equivalent text).
    if fuzzy && normalize_ws_with_offsets(&old_lf).0 == normalize_ws_with_offsets(&new_lf).0 {
        return Err(crate::error::Error::InvalidInput(
            "old_string and new_string are identical after whitespace normalization".into(),
        ));
    }

    // LF projection of the content + a byte-offset map back into the
    // original: matches are found in EOL-agnostic space, then spliced into
    // the original bytes so untouched regions keep their exact endings.
    let (content_lf, lf_offsets) = normalize_lf_with_offsets(content);
    // Variant resolution (backlog 838b6f4e C): on an exact miss, the
    // escape-normalized variants and whitespace-normalized matching absorb
    // the apostrophe trap before the loop gives up.
    let (old_lf, origin) = resolve_match_variant(&content_lf, &old_lf, fuzzy);
    let fuzzy = fuzzy || origin == MatchOrigin::WhitespaceNormalized;
    let mut out = String::with_capacity(content.len());
    let mut lf_pos = 0usize; // cursor in the LF projection
    let mut orig_pos = 0usize; // cursor in the original content
    let mut replaced = 0usize;
    while replaced < limit {
        let found = if fuzzy {
            fuzzy_find(&content_lf[lf_pos..], &old_lf).map(|(s, e)| (lf_pos + s, lf_pos + e))
        } else {
            content_lf[lf_pos..]
                .find(&old_lf)
                .map(|i| (lf_pos + i, lf_pos + i + old_lf.len()))
        };
        let Some((m_start, m_end)) = found else {
            break;
        };
        let (o_start, o_end) = map_lf_region_to_original(&lf_offsets, content, m_start, m_end);
        out.push_str(&content[orig_pos..o_start]);
        out.push_str(&new_string);
        orig_pos = o_end;
        lf_pos = m_end;
        replaced += 1;
    }
    if replaced == 0 {
        return Ok(None);
    }
    out.push_str(&content[orig_pos..]);
    Ok(Some(SpliceOutcome {
        new_content: out,
        origin,
    }))
}

/// Count non-overlapping matches of `needle` in `content` using the same
/// EOL-agnostic (and optionally fuzzy-whitespace) matching as the literal
/// splice — the batch ambiguity guard's counter (plan be16ea36 step 4). Public
/// because the lead's `review_fix` (mnemo2) reuses it for its exactly-once
/// guard instead of carrying a second matcher (plan f89fd63d step 1): the
/// lead's fix must match exactly what a worker `file_edit` would match.
pub fn count_matches(content: &str, needle: &str, fuzzy: bool) -> usize {
    let (content_lf, _) = normalize_lf_with_offsets(content);
    let needle_lf = normalize_line_endings(needle, "\n");
    if needle_lf.is_empty() {
        return 0;
    }
    // Variant-aware (backlog 838b6f4e C): count with the same effective
    // needle the splice will use, so a variant-matched anchor's ambiguity
    // is still caught.
    let (needle_lf, origin) = resolve_match_variant(&content_lf, &needle_lf, fuzzy);
    let fuzzy = fuzzy || origin == MatchOrigin::WhitespaceNormalized;
    let mut count = 0usize;
    let mut pos = 0usize;
    while pos <= content_lf.len() {
        let found = if fuzzy {
            fuzzy_find(&content_lf[pos..], &needle_lf).map(|(s, e)| (pos + s, pos + e))
        } else {
            content_lf[pos..]
                .find(&needle_lf)
                .map(|i| (pos + i, pos + i + needle_lf.len()))
        };
        match found {
            Some((_, end)) if end > pos => {
                count += 1;
                pos = end;
            }
            _ => break,
        }
    }
    count
}

/// A batch item's failure (plan be16ea36 step 4): names the item's 1-based
/// index, the batch size, and the anchor excerpt, preserving the source
/// error's class (NotFound stays drift-class so the stale-read gate arms;
/// everything else is a caller error).
pub(crate) fn batch_item_error(
    index: usize,
    total: usize,
    old_string: &str,
    source: crate::error::Error,
) -> crate::error::Error {
    let prefix = format!(
        "edit {}/{} failed (anchor: '{}')",
        index + 1,
        total,
        anchor_excerpt(old_string)
    );
    match source {
        crate::error::Error::NotFound(msg) => {
            crate::error::Error::NotFound(format!("{prefix}: {msg}"))
        }
        other => crate::error::Error::InvalidInput(format!("{prefix}: {other}")),
    }
}

/// The anchor excerpt for batch error messages: the first line of the item's
/// old_string, truncated to keep the error readable (plan be16ea36 step 4 —
/// the error names the anchor index and the first line of its old_string).
pub(crate) fn anchor_excerpt(old_string: &str) -> String {
    let first = old_string.lines().next().unwrap_or("");
    const MAX: usize = 100;
    if first.chars().count() <= MAX {
        first.to_string()
    } else {
        let truncated: String = first.chars().take(MAX).collect();
        format!("{truncated}…")
    }
}

/// Project `s` to LF-only line endings, returning the projection plus, for
/// each byte of the projection, the byte offset in `s` it came from (one
/// entry per byte, so byte-index lookups stay aligned; a multi-byte char
/// repeats its offset). A "\r\n" pair projects to one '\n' tagged with the
/// '\n' byte's offset (the '\r' has no image); a lone '\r' projects to '\n'
/// tagged with its own offset. This is the matching substrate for the
/// EOL-agnostic literal path: an LF-normalized needle matches the projection
/// regardless of the file's per-line ending style.
pub(crate) fn normalize_lf_with_offsets(s: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(s.len());
    let mut offsets: Vec<usize> = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if i + 1 < bytes.len() && bytes[i + 1] == b'\n' => {
                out.push('\n');
                offsets.push(i + 1);
                i += 2;
            }
            b'\r' => {
                out.push('\n');
                offsets.push(i);
                i += 1;
            }
            _ => {
                let ch = s[i..].chars().next().expect("i is a char boundary");
                out.push(ch);
                for _ in 0..ch.len_utf8() {
                    offsets.push(i);
                }
                i += ch.len_utf8();
            }
        }
    }
    (out, offsets)
}

/// Map a match region `[m_start, m_end)` in the LF projection back to byte
/// offsets in the original content. The start extends back across the '\r'
/// when the match opens at the '\n' of a "\r\n" pair (the needle's leading
/// line ending represents the whole pair); the end is exclusive, one past
/// the original char carrying the last matched byte.
pub(crate) fn map_lf_region_to_original(
    lf_offsets: &[usize],
    content: &str,
    m_start: usize,
    m_end: usize,
) -> (usize, usize) {
    // Defensive (review H1): an empty match region has no bytes to map —
    // the callers reject empty anchors upstream; clamp to the map's bounds
    // instead of underflowing on `m_end - 1`.
    if m_end == 0 {
        let pos = lf_offsets.get(m_start).copied().unwrap_or(content.len());
        return (pos, pos);
    }
    let bytes = content.as_bytes();
    let mut o_start = lf_offsets[m_start];
    if bytes[o_start] == b'\n' && o_start > 0 && bytes[o_start - 1] == b'\r' {
        o_start -= 1;
    }
    let last = lf_offsets[m_end - 1];
    let char_len = content[last..].chars().next().map_or(1, |c| c.len_utf8());
    (o_start, last + char_len)
}

/// One op in an ops array: either the compact line-op string form
/// (`'i101:text'`, `'b5:x'`, `'d202-205'`, `'r102:x'`) or an anchor-based [`EditItem`]
/// object. One array carries both forms, so a single field covers compact
/// line-targeted ops and byte-exact anchor edits. A read-receipt cite gets
/// its OWN variant (plans f302cc0e, f89fd63d step 2) rather than riding in
/// as a line op: its range arrives in PRE-CALL coordinates — the cited
/// read's numbering translated through every file-tool write recorded since
/// that read — and only the apply phase, seeing the ops that precede it,
/// can map it on through them and check for overlap.
#[derive(Debug)]
pub(crate) enum EditOp {
    Line(LineOp),
    Anchor(EditItem),
    /// A `from_read` cite that [`resolve_read_anchors`] validated against
    /// the pre-call bytes and already mapped into PRE-CALL coordinates (the
    /// cited read's numbering translated through the file-tool writes
    /// recorded since that read); [`apply_ops`] maps that range on through
    /// the earlier ops.
    ReadCite(ReadCiteOp),
}

/// The verbs of the compact line-op grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LineVerb {
    /// `i101:text` — insert the payload as new line(s) AFTER line 101;
    /// `i0:` inserts at the very top, `i<line count>:` appends at EOF.
    InsertAfter,
    /// `b101:text` — insert the payload BEFORE line 101 (`b1:` = top).
    InsertBefore,
    /// `d202-205` — delete lines 202-205 inclusive (`d202` single line,
    /// `d100-` through EOF).
    Delete,
    /// `r102:text` — replace the line (or the range `r100-120:text`) with
    /// the payload; the payload may be empty (one empty line).
    Replace,
}

/// The line span a compact op covers: one line, a bounded range, or
/// everything through EOF (`d100-`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Span {
    Single,
    Through(usize),
    ToEof,
}

/// A parsed compact line op — `{verb}{N|N-M|N-}[:payload]`, 1-indexed
/// inclusive, matching the `lines` tuple's semantics. Multi-line payloads
/// ride JSON newline escapes.
#[derive(Debug, Clone)]
pub(crate) struct LineOp {
    /// The original op text, echoed in error messages.
    pub(crate) raw: String,
    pub(crate) verb: LineVerb,
    /// The anchor line (1-indexed; `i0` is the one zero special: top of file).
    pub(crate) start: usize,
    pub(crate) span: Span,
    /// The text after the FIRST ':' — verbatim (only `r` may be empty).
    pub(crate) payload: Option<String>,
}

/// A validated read-receipt cite (plans f302cc0e, f89fd63d step 2):
/// `start`/`end` are 1-indexed inclusive lines in the cited read's
/// numbering, already translated through every file-tool write recorded
/// since that read — i.e. the coordinates of the file as it is on disk
/// when this call starts. [`apply_ops`] maps that range on through every
/// preceding op's line shifts (a line-level diff of the pre-ops content
/// against the running content) and refuses the array when an earlier op
/// already changed one of the cited lines.
#[derive(Debug)]
pub(crate) struct ReadCiteOp {
    /// The cite's label, echoed in error messages (`from_read <id>`).
    pub(crate) raw: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The replacement for `start..=end` verbatim.
    pub(crate) payload: Option<String>,
}

/// Parse the raw ops array into [`EditOp`]s: a string element is a compact
/// line op, an object element an anchor [`EditItem`]. Errors name the
/// element's index and its text and repeat the grammar, so a bad op never
/// needs a guessing round-trip.
pub(crate) fn parse_ops(values: &[serde_json::Value]) -> Result<Vec<EditOp>> {
    let mut ops = Vec::with_capacity(values.len());
    for (idx, value) in values.iter().enumerate() {
        match value {
            serde_json::Value::String(raw) => ops.push(parse_line_op(raw, idx)?),
            serde_json::Value::Object(_) => {
                let item: EditItem = serde_json::from_value(value.clone()).map_err(|e| {
                    crate::error::Error::InvalidInput(format!(
                    "ops[{idx}] is not a valid anchor item ({e}) — expected \
                     {{old_string, new_string, count?, fuzzy_whitespace?}} \
                     (verbatim anchor) or {{from_read, lines, new_string}} \
                     (read-receipt cite, backlog 3fdc605f)"
                    ))
                })?;
                ops.push(EditOp::Anchor(item));
            }
            _ => {
                return Err(crate::error::Error::InvalidInput(format!(
                    "ops[{idx}] is not a valid op — expected a compact op string \
                     (e.g. 'd202-205', 'i101:text', 'r102:x') or an anchor object \
                     ({{old_string, new_string}} or {{from_read, lines, new_string}})"
                )))
            }
        }
    }
    Ok(ops)
}

/// The compact-op error prefix: names the element, echoes the op, and
/// repeats the grammar, so every rejection is self-explanatory.
fn op_error(idx: usize, raw: &str, detail: impl std::fmt::Display) -> crate::error::Error {
    crate::error::Error::InvalidInput(format!(
        "ops[{idx}] '{raw}': {detail} — compact ops are \
         {{i|b|d|r}}{{N|N-M|N-}}[:payload], 1-indexed inclusive \
         (e.g. 'i101:text' insert after, 'b101:text' insert before, \
         'd202-205' delete, 'r102:text' replace)"
    ))
}

/// A drift-class compact-op rejection — kept `NotFound` so the stale-read
/// gate arms, exactly like the anchor path's misses.
fn op_drift_error(idx: usize, raw: &str, msg: impl std::fmt::Display) -> crate::error::Error {
    crate::error::Error::NotFound(format!("ops[{idx}] '{raw}': {msg}"))
}

/// Parse one compact line op: `{verb}{range}[:{payload}]`, split on the
/// FIRST ':' (the payload keeps any further colons and rides verbatim).
/// Insert verbs take a single line number; delete takes no payload; a
/// replace's payload may be empty (one empty line).
fn parse_line_op(raw: &str, idx: usize) -> Result<EditOp> {
    let mut chars = raw.chars();
    let verb_ch = chars
        .next()
        .ok_or_else(|| op_error(idx, raw, "the op is empty"))?;
    let verb = match verb_ch {
        'i' => LineVerb::InsertAfter,
        'b' => LineVerb::InsertBefore,
        'd' => LineVerb::Delete,
        'r' => LineVerb::Replace,
        other => {
            return Err(op_error(
                idx,
                raw,
                format!(
                    "unknown verb '{other}' — expected i (insert after), \
                     b (insert before), d (delete), or r (replace)"
                ),
            ))
        }
    };
    let rest = &raw[verb_ch.len_utf8()..];
    let (range_part, payload) = match rest.split_once(':') {
        Some((range, payload)) => (range, Some(payload.to_string())),
        None => (rest, None),
    };
    match verb {
        LineVerb::Delete => {
            if payload.is_some() {
                return Err(op_error(
                    idx,
                    raw,
                    "a delete takes no payload — use 'd202-205', for example",
                ));
            }
        }
        LineVerb::InsertAfter | LineVerb::InsertBefore => match payload.as_deref() {
            None => {
                return Err(op_error(
                    idx,
                    raw,
                    "missing ':' and the text to insert — use 'i101:text' or 'b101:text'",
                ))
            }
            Some("") => {
                return Err(op_error(
                    idx,
                    raw,
                    "the insert payload is empty — provide the text after ':'",
                ))
            }
            Some(_) => {}
        },
        LineVerb::Replace => {
            if payload.is_none() {
                return Err(op_error(
                    idx,
                    raw,
                    "missing ':' — a replace takes the replacement text after it \
                     (it may be empty: 'r102:' leaves one empty line)",
                ));
            }
        }
    }
    let (start, span) = parse_line_range(range_part, idx, raw)?;
    if matches!(verb, LineVerb::InsertAfter | LineVerb::InsertBefore) && span != Span::Single {
        return Err(op_error(
            idx,
            raw,
            "insert takes a single line number, not a range — use 'i101:text'",
        ));
    }
    if start == 0 && !matches!(verb, LineVerb::InsertAfter) {
        return Err(op_error(
            idx,
            raw,
            "line numbers are 1-indexed (only 'i0:' is special: top of file)",
        ));
    }
    Ok(EditOp::Line(LineOp {
        raw: raw.to_string(),
        verb,
        start,
        span,
        payload,
    }))
}

/// Parse a compact op's range: `N` | `N-M` | `N-` (a trailing '-' means
/// through EOF). Returns the 1-indexed start and the span.
fn parse_line_range(range: &str, idx: usize, raw: &str) -> Result<(usize, Span)> {
    if range.is_empty() {
        return Err(op_error(idx, raw, "missing the line number"));
    }
    let (start_part, end_part) = match range.split_once('-') {
        Some((start, end)) => (start, Some(end)),
        None => (range, None),
    };
    let start = parse_line_number(start_part, idx, raw)?;
    let span = match end_part {
        None => Span::Single,
        Some("") => Span::ToEof,
        Some(end) => {
            let end_line = parse_line_number(end, idx, raw)?;
            if end_line < start {
                return Err(op_error(
                    idx,
                    raw,
                    format!("the range end {end_line} is before its start {start}"),
                ));
            }
            Span::Through(end_line)
        }
    };
    Ok((start, span))
}

/// Parse one decimal line number (digits only).
fn parse_line_number(part: &str, idx: usize, raw: &str) -> Result<usize> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(op_error(
            idx,
            raw,
            format!("'{part}' is not a line number (digits only)"),
        ));
    }
    part.parse::<usize>()
        .map_err(|_| op_error(idx, raw, format!("'{part}' is too large for a line number")))
}

/// The engine's item-level validation (moved from file_edit's batch
/// validation, plan be16ea36 step 4): every ANCHOR op needs a non-empty
/// `old_string` and a real change — an empty anchor matches everywhere
/// (the empty-needle hazard the single mode rejects) and used to reach a
/// subtraction underflow in the EOL-agnostic core; and the observed incident
/// shape (old_string == new_string) is rejected pre-write. Line ops need
/// neither here — their bounds are checked against the content at apply
/// time.
pub(crate) fn validate_op_items(ops: &[EditOp]) -> Result<()> {
    for (idx, op) in ops.iter().enumerate() {
        let EditOp::Anchor(item) = op else { continue };
        let position = format!("edit {}/{}", idx + 1, ops.len());
        if let Some(id) = &item.from_read {
            // The read-reference form (backlog 3fdc605f): exactly one of the
            // two anchor forms, and the cite needs its range.
            if !item.old_string.is_empty() {
                return Err(crate::error::Error::InvalidInput(format!(
                    "{position} sets BOTH anchor forms — exactly one per item: \
                     {{old_string, new_string}} (verbatim) or \
                     {{from_read, lines, new_string}} (read-receipt cite)"
                )));
            }
            match item.lines.as_deref() {
                Some([start, end]) if *start >= 1 && *end >= *start => {}
                _ => {
                    return Err(crate::error::Error::InvalidInput(format!(
                        "{position} cites from_read '{id}' but lines is not \
                         [start, end] (1-indexed, inclusive, end >= start)"
                    )))
                }
            }
            continue;
        }
        if item.old_string.is_empty() {
            return Err(crate::error::Error::InvalidInput(format!(
                "edit {}/{} has an empty old_string — every batch item needs an \
                 anchor (an empty anchor matches everywhere and would corrupt \
                 the file)",
                idx + 1,
                ops.len()
            )));
        }
        if item.old_string == item.new_string {
            return Err(crate::error::Error::InvalidInput(format!(
                "no-op edit: edit {}/{} has old_string == new_string — nothing \
                 to change",
                idx + 1,
                ops.len()
            )));
        }
    }
    Ok(())
}

/// Resolve the read-reference ops (`from_read` anchors, backlog 3fdc605f,
/// plan 5a21fc8f) against the CURRENT file bytes — the receipt validation
/// is server-side (path match + range-within-coverage + per-line hash), so
/// ANY drift hard-fails here with the fresh-read steering and nothing is
/// written. Each validated cite becomes an [`EditOp::ReadCite`], which
/// keeps its range in the cited read's coordinates TRANSLATED through the
/// file-tool writes recorded since that read (plan f89fd63d step 2) — the
/// pre-call coordinates apply_ops' in-call translation expects. The apply
/// phase translates it on through the ops that precede it in the array and
/// refuses an in-call overlap, because the read's line numbers and the
/// running content's diverge as soon as an earlier op changes the line
/// count. Verbatim anchors and compact line ops pass through untouched.
pub(crate) fn resolve_read_anchors(
    validated_path: &std::path::Path,
    content: &str,
    ops: Vec<EditOp>,
) -> Result<Vec<EditOp>> {
    let mut resolved = Vec::with_capacity(ops.len());
    for op in ops {
        let EditOp::Anchor(item) = op else {
            resolved.push(op);
            continue;
        };
        let Some(id) = item.from_read.clone() else {
            resolved.push(EditOp::Anchor(item));
            continue;
        };
        // validate_op_items already enforced the shape; stay defensive
        // anyway — a mis-shaped cite never reaches the apply engine.
        let Some(lines) = item.lines.as_deref() else {
            return Err(crate::error::Error::InvalidInput(format!(
                "from_read '{id}' cites no lines [start, end]"
            )));
        };
        if lines.len() != 2 || lines[0] == 0 || lines[1] < lines[0] {
            return Err(crate::error::Error::InvalidInput(format!(
                "from_read '{id}' needs lines [start, end] (1-indexed, inclusive, \
                 end >= start) — got {lines:?}"
            )));
        }
        let (start, end) =
            super::read_registry::resolve(&id, validated_path, lines[0], lines[1], content)?;
        // The cite keeps the READ's coordinates, translated through the
        // file-tool writes recorded since that read (plan f89fd63d step 2)
        // — they are pre-call coordinates, exactly the frame apply_ops'
        // in-call translation starts from, so it must NOT be collapsed
        // into a line op here.
        resolved.push(EditOp::ReadCite(ReadCiteOp {
            raw: format!("from_read {id}"),
            start,
            end,
            payload: Some(item.new_string.clone()),
        }));
    }
    Ok(resolved)
}

/// Apply every op IN ORDER to the in-memory content and return the combined
/// new content plus success notes. The caller writes ONCE, so any failing op
/// aborts the whole array with every file untouched on disk (atomicity).
///
/// Anchor ops behave exactly as `file_edit`'s batch always has (ambiguity
/// guard, escape-normalization fallbacks, drift-class misses with the
/// first-difference pointer, per-item success notes). Line ops are matched
/// against the content AS LEFT by the preceding ops — the same contract the
/// anchors have, so a mixed array's line numbers reflect every earlier op.
/// Read-receipt cites are the one exception (plans f302cc0e, f89fd63d step
/// 2): their ranges arrive in PRE-CALL coordinates — the cited read's
/// numbering translated through every file-tool write recorded since that
/// read — so each is mapped on through the earlier ops' line shifts before
/// it is applied, and a cite whose lines an earlier op already changed
/// refuses the whole array.
/// Emission artifacts are validated per op on its payload and once on the
/// combined result's brace delta — a growth names the offending op(s) from
/// the deficit trail (backlog 08d2125d); the diff itself is the caller's job.
/// `artifact_check=false` skips the whole emission-artifact family — the
/// explicit escape hatch for a legitimate edit the guard false-tripped
/// (verify the result yourself first: `cargo check` / `rustfmt --check`).
pub(crate) fn apply_ops(
    path: &str,
    content: &str,
    ops: &[EditOp],
    fuzzy_default: bool,
    artifact_check: bool,
    validated_path: &Path,
) -> Result<(String, Vec<String>)> {
    let le = detect_line_ending(content);
    let total = ops.len();
    let track = artifact_check && checks_brace_balance(path);
    let mut current = content.to_string();
    let mut notes: Vec<String> = Vec::new();
    // Read-receipt cites ride in PRE-CALL coordinates: the cited read's
    // numbering already translated through every file-tool write recorded
    // since that read (plans f302cc0e, f89fd63d step 2), so they name the
    // file as it is before any op in this array runs — capture the pre-ops
    // lines once: the translation in the loop is exactly the line-level
    // diff between these and the running content, and an untouched cite
    // short-circuits on equality.
    let read_lines: Vec<&str> = content.lines().collect();
    // The running brace/bracket/paren deficit after each op — the exact
    // attribution trail for a positive combined delta (backlog 08d2125d).
    let mut deficits: Vec<usize> = Vec::new();
    if track {
        deficits.push(rust_brace_deficit(content));
    }
    for (idx, op) in ops.iter().enumerate() {
        match op {
            EditOp::Anchor(item) => {
                let fuzzy = item.fuzzy_whitespace.unwrap_or(fuzzy_default);
                // Ambiguity guard: without an explicit count the anchor must
                // match exactly once in the content as left by the preceding
                // ops.
                if item.count.is_none() {
                    let occurrences = count_matches(&current, &item.old_string, fuzzy);
                    if occurrences > 1 {
                        return Err(crate::error::Error::InvalidInput(format!(
                            "edit {}/{} is ambiguous: its old_string ('{}') matches \
                             {occurrences} times — pass count on the item to replace \
                             more than one occurrence",
                            idx + 1,
                            total,
                            anchor_excerpt(&item.old_string)
                        )));
                    }
                }
                let limit = item.count.unwrap_or(1).max(1);
                match literal_splice(&current, &item.old_string, &item.new_string, fuzzy, limit)? {
                    Some(SpliceOutcome {
                        new_content: next,
                        origin,
                    }) if next != current => {
                        if let Some(note) = origin.note() {
                            notes.push(format!("edit {}/{total}: {note}", idx + 1));
                        }
                        current = next;
                    }
                    Some(_) => {
                        return Err(batch_item_error(
                            idx,
                            total,
                            &item.old_string,
                            crate::error::Error::NotFound(
                                "the item produced no change (new_string equals the matched \
                                 region after line-ending normalization)"
                                    .into(),
                            ),
                        ))
                    }
                    None => {
                        // First-difference pointer (backlog 838b6f4e D), scoped
                        // to the content as left by the preceding ops. The
                        // current-text excerpt and its receipt describe the
                        // PRE-CALL `content` — the bytes on disk, since a
                        // failure writes nothing (plan f89fd63d step 3): a
                        // receipt over the running content could hash lines
                        // the file never holds.
                        let detail = near_miss_diagnostic(&current, &item.old_string)
                            .map(|d| format!(" — {d}"))
                            .unwrap_or_default();
                        return Err(batch_item_error(
                            idx,
                            total,
                            &item.old_string,
                            drift_error_with_excerpt(
                                format!("old_string not found in file{detail}"),
                                validated_path,
                                content,
                                &item.old_string,
                            ),
                        ));
                    }
                }
            }
            EditOp::Line(line_op) => {
                current = apply_line_op(&current, le, line_op, idx)?;
            }
            // A read-receipt cite names lines in PRE-CALL coordinates — the
            // cited read's numbering, translated through every file-tool
            // write recorded since that read (plans f302cc0e, f89fd63d
            // step 2), i.e. the content as it was before this call — while
            // every other op works in the running coordinates. Translate
            // through the earlier ops' perturbations first, so the cite
            // lands on exactly the lines it validated (a cite no earlier op
            // disturbed is byte-identical to the pre-fix blind apply).
            EditOp::ReadCite(cite) => {
                let current_lines: Vec<&str> = current.lines().collect();
                let (start, end) =
                    translate_cite_range(&read_lines, &current_lines, cite, idx, total)?;
                let line_op = LineOp {
                    raw: cite.raw.clone(),
                    verb: LineVerb::Replace,
                    start,
                    span: Span::Through(end),
                    payload: cite.payload.clone(),
                };
                current = apply_line_op(&current, le, &line_op, idx)?;
            }
        }
        if track {
            deficits.push(rust_brace_deficit(&current));
        }
    }
    // Per-op line-scoped emission checks (review L2): the ops' join would
    // weaken the sentinel exact-match (a longer join escapes it) and
    // false-positive the dup-doc-line check across op boundaries (two ops'
    // boundary lines are adjacent in the join but not in the spliced
    // result).
    if artifact_check {
        for op in ops {
            match op {
                EditOp::Anchor(item) => validate_emission_artifacts_lines(path, &item.new_string)?,
                EditOp::Line(line_op) => {
                    if let Some(payload) = line_op.payload.as_deref() {
                        if !payload.is_empty() {
                            validate_emission_artifacts_lines(path, payload)?;
                        }
                    }
                }
                // A cite's payload is validated exactly as the line-op
                // form's was before it got its own variant (plan f302cc0e).
                EditOp::ReadCite(cite) => {
                    if let Some(payload) = cite.payload.as_deref() {
                        if !payload.is_empty() {
                            validate_emission_artifacts_lines(path, payload)?;
                        }
                    }
                }
            }
        }
    }
    // One combined brace-delta check for the whole array (delta-scoped, so
    // the combined result is the right scope) — attributed per op from the
    // deficit trail (backlog 08d2125d).
    validate_ops_brace_delta(path, &deficits, ops)?;
    if current == content {
        return Err(crate::error::Error::InvalidInput(
            "the ops produced no change — the result equals the current content".into(),
        ));
    }
    Ok((current, notes))
}

/// Map a read-receipt cite's range from PRE-CALL coordinates into the
/// running content's coordinates (plans f302cc0e, f89fd63d step 2).
/// "Pre-call" is the cited read's numbering translated through every
/// file-tool write recorded since that read, i.e. the bytes the file had
/// before this call's ops. The mapping rides a line-level diff of the
/// pre-ops content against the running content: every line the earlier ops
/// left untouched survives in an Equal block, so a cite whose range fits
/// entirely inside one block lands on exactly the lines it validated,
/// however many insert/delete/replace/anchor ops preceded it — including an
/// earlier cite, whose replacement is itself just another perturbation.
///
/// A cite whose range is NOT intact refuses the whole array (atomicity):
/// when an earlier op replaced or deleted one of its lines, or inserted
/// new lines strictly inside the range, the contiguous block it names no
/// longer exists contiguously. That is an overlap conflict inside THIS
/// call's array — the receipt validated cleanly against the disk bytes,
/// so nothing drifted — and the message steers to split the edit and
/// re-read. Deliberately not drift-class (it carries no stale-read
/// marker): a re-read alone cannot resolve an in-call conflict, and
/// arming the stale-read gate would count it as content drift.
fn translate_cite_range(
    read_lines: &[&str],
    current_lines: &[&str],
    cite: &ReadCiteOp,
    idx: usize,
    total: usize,
) -> Result<(usize, usize)> {
    // The unperturbed case — no op before this cite, or the earlier ops
    // netted back to the original bytes: the cite's pre-call (arrival)
    // coordinates ARE the running coordinates, so the diff below is skipped
    // entirely.
    if read_lines == current_lines {
        return Ok((cite.start, cite.end));
    }
    let diff = TextDiff::from_slices(read_lines, current_lines);
    // The 1-indexed inclusive cite range as 0-based half-open bounds, for
    // comparing against DiffOp's old/new ranges.
    let (start0, end0) = (cite.start - 1, cite.end);
    for op in diff.ops() {
        if op.tag() != DiffTag::Equal {
            continue;
        }
        let old = op.old_range();
        if old.start <= start0 && end0 <= old.end {
            let new = op.new_range();
            return Ok((
                new.start + (start0 - old.start) + 1,
                new.start + (end0 - old.start),
            ));
        }
    }
    Err(crate::error::Error::InvalidInput(format!(
        "edit {}/{}: read-receipt cite '{}' (lines [{}, {}]) cannot be applied — \
         an earlier op in the same array already changed lines in that range \
         (or inserted/deleted lines inside it), so the cited lines are no \
         longer intact in the running content. Split the edit — send the cite \
         in its own call, or move it ahead of the op that touches its lines — \
         and re-read the file (read_files, this exact path) if you need fresh \
         line numbers. Nothing was written.",
        idx + 1,
        total,
        cite.raw,
        cite.start,
        cite.end
    )))
}

/// Apply one compact line op to `content` (the running result) and return
/// the new content. Line numbers are 1-indexed inclusive against `content`
/// as it stands; bounds mirror the `lines` tuple's semantics — a range end
/// clamps to the last line (a start beyond EOF is a drift-class error).
fn apply_line_op(content: &str, le: &str, op: &LineOp, idx: usize) -> Result<String> {
    let lines: Vec<&str> = content.lines().collect();
    let count = lines.len();
    let payload_lines: Vec<String> = match op.payload.as_deref() {
        Some(payload) => {
            let normalized = denormalize_literal_newlines(&normalize_line_endings(payload, le));
            normalized.split(le).map(|line| line.to_string()).collect()
        }
        None => Vec::new(),
    };
    match op.verb {
        LineVerb::InsertAfter => {
            if op.start > count {
                return Err(op_drift_error(
                    idx,
                    &op.raw,
                    with_fresh_read_nudge(format!(
                        "line {} is past the end of the file ({count} lines) — \
                         nothing to insert after",
                        op.start
                    )),
                ));
            }
            let mut parts: Vec<String> = Vec::with_capacity(count + payload_lines.len());
            parts.extend(lines[..op.start].iter().map(|line| line.to_string()));
            parts.extend(payload_lines);
            parts.extend(lines[op.start..].iter().map(|line| line.to_string()));
            Ok(join_lines(parts, le, content))
        }
        LineVerb::InsertBefore => {
            if count == 0 {
                return Err(op_error(
                    idx,
                    &op.raw,
                    "the file is empty — use 'i0:<text>' to insert its first line",
                ));
            }
            if op.start > count {
                return Err(op_drift_error(
                    idx,
                    &op.raw,
                    with_fresh_read_nudge(format!(
                        "line {} is past the end of the file ({count} lines) — \
                         nothing to insert before",
                        op.start
                    )),
                ));
            }
            let mut parts: Vec<String> = Vec::with_capacity(count + payload_lines.len());
            parts.extend(lines[..op.start - 1].iter().map(|line| line.to_string()));
            parts.extend(payload_lines);
            parts.extend(lines[op.start - 1..].iter().map(|line| line.to_string()));
            Ok(join_lines(parts, le, content))
        }
        LineVerb::Delete => {
            if count == 0 {
                return Err(op_drift_error(
                    idx,
                    &op.raw,
                    with_fresh_read_nudge("no lines to delete (the file is empty)"),
                ));
            }
            if op.start > count {
                return Err(op_drift_error(
                    idx,
                    &op.raw,
                    with_fresh_read_nudge(format!(
                        "line {} is past the end of the file ({count} lines)",
                        op.start
                    )),
                ));
            }
            let end_idx = span_end_index(&op.span, op.start, count);
            let mut parts: Vec<String> = Vec::with_capacity(count);
            parts.extend(lines[..op.start - 1].iter().map(|line| line.to_string()));
            parts.extend(lines[end_idx + 1..].iter().map(|line| line.to_string()));
            Ok(join_lines(parts, le, content))
        }
        LineVerb::Replace => {
            if count == 0 {
                return Err(op_drift_error(
                    idx,
                    &op.raw,
                    with_fresh_read_nudge("no lines to replace (the file is empty)"),
                ));
            }
            if op.start > count {
                return Err(op_drift_error(
                    idx,
                    &op.raw,
                    with_fresh_read_nudge(format!(
                        "line {} is past the end of the file ({count} lines)",
                        op.start
                    )),
                ));
            }
            let end_idx = span_end_index(&op.span, op.start, count);
            let mut parts: Vec<String> = Vec::with_capacity(count + payload_lines.len());
            parts.extend(lines[..op.start - 1].iter().map(|line| line.to_string()));
            parts.extend(payload_lines);
            parts.extend(lines[end_idx + 1..].iter().map(|line| line.to_string()));
            let next = join_lines(parts, le, content);
            if next == content {
                return Err(op_error(
                    idx,
                    &op.raw,
                    "produced no change — the payload equals the replaced line(s)",
                ));
            }
            Ok(next)
        }
    }
}

/// The 0-based index of the last line a span covers. The start is already
/// validated to be within the file; a bounded end clamps to the last line.
fn span_end_index(span: &Span, start: usize, count: usize) -> usize {
    match span {
        Span::Single => start - 1,
        Span::Through(end) => (*end).min(count) - 1,
        Span::ToEof => count - 1,
    }
}

/// Rebuild the file from its line parts: join with the detected ending and
/// re-append the trailing newline only when the original carried one AND
/// lines remain — deleting every line yields empty content, not a lone
/// newline.
fn join_lines(parts: Vec<String>, le: &str, original: &str) -> String {
    let mut out = parts.join(le);
    if !parts.is_empty() && original.ends_with('\n') {
        out.push_str(le);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The receipt id and line span an excerpt header advertises, so a test
    /// can cite exactly what a miss served.
    fn excerpt_header(excerpt: &str) -> (String, usize, usize) {
        let header = excerpt.lines().next().expect("an excerpt has a header");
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

    /// Plan f89fd63d step 3: a literal miss with a near-miss position hands
    /// back the current text in `read_files`' own numbered format plus a
    /// receipt minted over exactly those lines — the whole point is that the
    /// corrected retry cites it and never needs a full re-read.
    #[test]
    fn miss_with_near_miss_serves_numbered_excerpt_and_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let content = "alpha line\nbeta line\ngamma line\n";
        let excerpt = near_miss_excerpt(&path, content, "alpha line\nbeta LINE\ngamma line")
            .expect("a near miss serves the current text");
        assert!(excerpt.starts_with(NEAR_MISS_EXCERPT_MARK), "{excerpt}");
        let (id, start, end) = excerpt_header(&excerpt);
        assert_eq!((start, end), (1, 3));
        // `read_files`' format: `N: text`, no padding.
        let served: Vec<&str> = excerpt.lines().skip(1).collect();
        assert_eq!(
            served,
            vec!["1: alpha line", "2: beta line", "3: gamma line"]
        );
        // The minted receipt names exactly those lines and hash-verifies
        // against the bytes on disk.
        let (resolved_start, resolved_end) =
            crate::tool::agent::read_registry::resolve(&id, &path, start, end, content)
                .expect("the excerpt's receipt resolves against the file");
        assert_eq!((resolved_start, resolved_end), (start, end));
    }

    /// The window is capped: a needle spanning many lines would otherwise
    /// echo the whole file and re-create the context cost the excerpt is
    /// meant to avoid.
    #[test]
    fn excerpt_capped_at_40_lines_around_the_difference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let content: String = (1..=300).map(|n| format!("line {n}\n")).collect();
        // 41 needle lines starting at line 100; the first difference is the
        // first character of line 105.
        let needle: String = (100..=140)
            .map(|n| {
                if n == 105 {
                    "LINE 105\n".to_string()
                } else {
                    format!("line {n}\n")
                }
            })
            .collect();
        let excerpt = near_miss_excerpt(&path, &content, &needle).expect("a near miss");
        let served: Vec<&str> = excerpt.lines().skip(1).collect();
        assert_eq!(served.len(), 40, "the window is capped at 40 lines");
        let (_, start, end) = excerpt_header(&excerpt);
        assert_eq!((start, end), (85, 124), "40 lines centred on the difference");
        assert_eq!(served[0], "85: line 85", "numbering follows the file");
        assert_eq!(served[39], "124: line 124");
    }

    /// No near-miss position, no excerpt (and no receipt).
    #[test]
    fn no_excerpt_without_near_miss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let content = "alpha\nbeta\ngamma\n";
        assert!(
            near_miss_excerpt(&path, content, "zzz\nalpha").is_none(),
            "no 8-char shared prefix means nothing useful to show"
        );
        assert!(
            near_miss_excerpt(&path, content, "alp").is_none(),
            "a needle shorter than the prefix threshold is never a near miss"
        );
        assert!(
            near_miss_excerpt(&path, "", "alpha\nbeta").is_none(),
            "an empty file has nothing to serve"
        );
    }

    /// Finding f-e05a95ed: CR-only content. `content.lines()` splits on '\n'
    /// only, while the LF projection also turns a lone '\r' into '\n'. Taking
    /// line numbers from the projection put the match on line 6 of a
    /// one-line file, so `end - first + 1` underflowed (panic in debug). The
    /// window must be computed in the frame the served lines use.
    #[test]
    fn excerpt_on_lone_cr_content_maps_to_the_served_line_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let content = "s1\rs2\rs3\rs4\rs5\rs6\rTARGET\rend";
        let excerpt = near_miss_excerpt(&path, content, "s6\nTARGEY")
            .expect("a near miss on CR-only content still serves the text");
        let (id, start, end) = excerpt_header(&excerpt);
        // The whole file is ONE line in `content.lines()` (no '\n' at all).
        assert_eq!((start, end), (1, 1));
        let served: Vec<&str> = excerpt.lines().skip(1).collect();
        assert_eq!(served, vec![format!("1: {content}")]);
        // ...and the receipt hash-verifies against those same bytes.
        let (resolved_start, resolved_end) =
            crate::tool::agent::read_registry::resolve(&id, &path, start, end, content)
                .expect("the excerpt's receipt resolves on CR-only content");
        assert_eq!((resolved_start, resolved_end), (start, end));
    }

    /// A CRLF file serves `read_files`' terminator-stripped lines and the
    /// receipt still resolves against the CRLF bytes.
    #[test]
    fn excerpt_on_crlf_content_serves_stripped_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let content = "alpha line\r\nbeta line\r\ngamma line\r\ndelta line\r\n";
        let excerpt = near_miss_excerpt(&path, content, "alpha line\r\nbeta LINE\r\ngamma line")
            .expect("a near miss");
        let (id, start, end) = excerpt_header(&excerpt);
        assert_eq!((start, end), (1, 4));
        let served: Vec<&str> = excerpt.lines().skip(1).collect();
        assert_eq!(
            served,
            vec![
                "1: alpha line",
                "2: beta line",
                "3: gamma line",
                "4: delta line"
            ]
        );
        assert!(
            crate::tool::agent::read_registry::resolve(&id, &path, 2, 3, content).is_ok(),
            "the receipt hashes terminator-stripped lines"
        );
    }

    /// A file with no trailing newline still serves its last line, and the
    /// window never runs past it.
    #[test]
    fn excerpt_without_trailing_newline_serves_the_last_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let content = "alpha line\nbeta line\ngamma line";
        let excerpt = near_miss_excerpt(&path, content, "alpha line\nbeta LINE\ngamma line\nfour")
            .expect("a near miss");
        let (id, start, end) = excerpt_header(&excerpt);
        assert_eq!((start, end), (1, 3), "the window stops at the last line");
        let served: Vec<&str> = excerpt.lines().skip(1).collect();
        assert_eq!(
            served,
            vec!["1: alpha line", "2: beta line", "3: gamma line"]
        );
        assert!(
            crate::tool::agent::read_registry::resolve(&id, &path, start, end, content).is_ok()
        );
    }

    /// Parse an ops array literal and apply it to `content`.
    fn apply(
        path: &str,
        content: &str,
        values: &[serde_json::Value],
    ) -> Result<(String, Vec<String>)> {
        let ops = parse_ops(values)?;
        apply_ops(path, content, &ops, false, true, Path::new(path))
    }

    fn apply_ok(content: &str, values: &[serde_json::Value]) -> String {
        apply("a.txt", content, values).expect("ops should apply").0
    }

    fn apply_err(path: &str, content: &str, values: &[serde_json::Value]) -> String {
        apply(path, content, values)
            .expect_err("ops should fail")
            .to_string()
    }

    fn line_ops(raw: &[&str]) -> Vec<serde_json::Value> {
        raw.iter().map(|s| json!(s)).collect()
    }

    fn line(op: &EditOp) -> &LineOp {
        match op {
            EditOp::Line(line) => line,
            EditOp::ReadCite(_) => panic!("expected a line op"),
            EditOp::Anchor(_) => panic!("expected a line op"),
        }
    }

    /// Plans f302cc0e, f89fd63d step 2: a cite's range arrives in PRE-CALL
    /// coordinates, so an earlier ANCHOR op that shifts the line count must
    /// not move the cite's landing lines either — the translation is
    /// perturbation-agnostic (a line-level diff of the pre-ops content
    /// against the running result), not compact-op bookkeeping. Engine-level
    /// twin of the file_edit end-to-end regression; no receipt registry
    /// involved — the ops are constructed directly, which is why the cite
    /// here is written in pre-call coordinates.
    #[test]
    fn read_cite_translates_through_an_earlier_anchor_op() {
        let ops = vec![
            EditOp::Anchor(EditItem {
                old_string: "two".into(),
                new_string: "TWO\nTWO-B".into(),
                count: None,
                fuzzy_whitespace: None,
                from_read: None,
                lines: None,
            }),
            EditOp::ReadCite(ReadCiteOp {
                raw: "from_read rT".into(),
                start: 8,
                end: 9,
                payload: Some("REPLACED".into()),
            }),
        ];
        let (result, _) = apply_ops(
            "a.txt",
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
            &ops,
            false,
            true,
            Path::new("a.txt"),
        )
        .expect("the cite lands on the lines it cited");
        assert_eq!(
            result,
            "one\nTWO\nTWO-B\nthree\nfour\nfive\nsix\nseven\nREPLACED\nten\n"
        );
    }

    /// Backlog c19ec2ff (a) pin: an r-op whose payload carries the trailing
    /// newline restores a missing EOF newline — the payload "}\n" splits to
    /// ["}", ""] and the empty final element re-appends the newline
    /// (join_lines adds nothing because the original had no trailing
    /// newline). Locks the ops-mode half of the byte-faithful restore path.
    #[test]
    fn replace_op_payload_with_trailing_newline_restores_eof_newline() {
        assert_eq!(
            apply_ok("alpha\n}", &line_ops(&["r2:}\n"])),
            "alpha\n}\n"
        );
    }

    #[test]
    fn parse_covers_every_verb_and_span() {
        let values = line_ops(&[
            "i101:text",
            "b5:x",
            "d202",
            "d202-205",
            "d100-",
            "r102:a:b",
            "r100-120:t",
        ]);
        let ops = parse_ops(&values).expect("parse");
        let expected = [
            (LineVerb::InsertAfter, 101, Span::Single),
            (LineVerb::InsertBefore, 5, Span::Single),
            (LineVerb::Delete, 202, Span::Single),
            (LineVerb::Delete, 202, Span::Through(205)),
            (LineVerb::Delete, 100, Span::ToEof),
            (LineVerb::Replace, 102, Span::Single),
            (LineVerb::Replace, 100, Span::Through(120)),
        ];
        for (op, (verb, start, span)) in ops.iter().zip(expected) {
            let op = line(op);
            assert_eq!(op.verb, verb);
            assert_eq!(op.start, start);
            assert_eq!(op.span, span);
        }
        assert_eq!(line(&ops[0]).payload.as_deref(), Some("text"));
        // The payload splits on the FIRST ':' and keeps every later colon.
        assert_eq!(line(&ops[5]).payload.as_deref(), Some("a:b"));
    }

    #[test]
    fn parse_accepts_anchor_objects_in_the_same_array() {
        let values = vec![json!("d1"), json!({"old_string": "a", "new_string": "b"})];
        let ops = parse_ops(&values).expect("parse");
        assert!(matches!(&ops[0], EditOp::Line(_)));
        match &ops[1] {
            EditOp::Anchor(item) => {
                assert_eq!(item.old_string, "a");
                assert_eq!(item.new_string, "b");
            }
            EditOp::ReadCite(_) => panic!("expected an anchor"),
            EditOp::Line(_) => panic!("expected an anchor"),
        }
    }

    #[test]
    fn parse_errors_name_the_element_and_the_grammar() {
        for (raw, needle) in [
            ("x102:text", "unknown verb"),
            ("", "the op is empty"),
            ("d202:x", "takes no payload"),
            ("i101", "missing ':'"),
            ("i101:", "payload is empty"),
            ("r102", "missing ':'"),
            ("d0", "1-indexed"),
            ("d5-2", "before its start"),
            ("dx", "not a line number"),
            ("i1-2:x", "single line number"),
            ("d99999999999999999999999", "too large"),
        ] {
            let err = parse_ops(&line_ops(&[raw])).unwrap_err().to_string();
            assert!(err.contains("ops[0]"), "{raw}: {err}");
            assert!(err.contains(needle), "{raw}: {err}");
            assert!(err.contains("compact ops are"), "{raw}: {err}");
        }
    }

    #[test]
    fn parse_rejects_unsupported_element_kinds() {
        let err = parse_ops(&[json!(7)]).unwrap_err().to_string();
        assert!(err.contains("ops[0]"), "{err}");
        assert!(err.contains("not a valid op"), "{err}");
        let err = parse_ops(&[json!({"old_string": 42})]).unwrap_err().to_string();
        assert!(err.contains("not a valid anchor item"), "{err}");
        // Missing old_string now PARSES — old_string defaults so the
        // read-receipt cite form (backlog 3fdc605f) needs none — and the
        // empty-anchor rejection lives in validate_op_items.
        let ops = parse_ops(&[json!({"new_string": "b"})]).unwrap();
        let err = validate_op_items(&ops).unwrap_err().to_string();
        assert!(err.contains("empty old_string"), "{err}");
    }

    #[test]
    fn insert_after_before_top_and_eof() {
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["i1:X"])), "a\nX\nb\nc\n");
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["b2:X"])), "a\nX\nb\nc\n");
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["i0:X"])), "X\na\nb\nc\n");
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["b1:X"])), "X\na\nb\nc\n");
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["i3:X"])), "a\nb\nc\nX\n");
        // A file without a trailing newline keeps its shape on an EOF insert.
        assert_eq!(apply_ok("a\nb\nc", &line_ops(&["i3:X"])), "a\nb\nc\nX");
        // A multi-line payload inserts one line per split.
        assert_eq!(apply_ok("a\nb\n", &line_ops(&["i1:X\nY"])), "a\nX\nY\nb\n");
    }

    #[test]
    fn insert_into_empty_file_and_before_requires_lines() {
        assert_eq!(apply_ok("", &line_ops(&["i0:text"])), "text");
        assert_eq!(apply_ok("", &line_ops(&["i0:a\nb"])), "a\nb");
        // `b` has nothing to insert before in an empty file — steered to i0.
        let err = apply_err("a.txt", "", &line_ops(&["b1:x"]));
        assert!(err.contains("the file is empty"), "{err}");
        assert!(err.contains("i0"), "{err}");
        // A usage error, not a drift-class failure: no fresh-read nudge.
        assert!(!err.contains(EDIT_STALE_READ_MARK), "{err}");
    }

    #[test]
    fn past_eof_errors_are_drift_class_and_name_the_op() {
        for raw in ["i5:x", "b5:x", "d5", "d5-", "r5:x", "r5-9:x"] {
            let err = apply_err("a.txt", "a\nb\n", &line_ops(&[raw]));
            assert!(err.contains("ops[0]"), "{raw}: {err}");
            assert!(
                err.contains("past the end of the file (2 lines)"),
                "{raw}: {err}"
            );
            assert!(err.contains(EDIT_STALE_READ_MARK), "{raw}: {err}");
        }
    }

    #[test]
    fn delete_single_range_to_eof_and_clamp() {
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["d2"])), "a\nc\n");
        assert_eq!(apply_ok("a\nb\nc\nd\n", &line_ops(&["d2-3"])), "a\nd\n");
        assert_eq!(apply_ok("a\nb\nc\nd\n", &line_ops(&["d2-"])), "a\n");
        // A range end past EOF clamps to the last line (mirrors `lines`).
        assert_eq!(apply_ok("a\nb\nc\nd\n", &line_ops(&["d2-99"])), "a\n");
        // Deleting the last line of a trailing-newline file keeps one.
        assert_eq!(apply_ok("a\nb\n", &line_ops(&["d2"])), "a\n");
        // Deleting every line yields empty content, not a lone newline.
        assert_eq!(apply_ok("a\nb\n", &line_ops(&["d1-"])), "");
        assert_eq!(apply_ok("a\nb", &line_ops(&["d1-2"])), "");
    }

    #[test]
    fn replace_single_range_multiline_and_empty_payload() {
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["r2:X"])), "a\nX\nc\n");
        assert_eq!(
            apply_ok("a\nb\nc\nd\n", &line_ops(&["r2-3:X\nY"])),
            "a\nX\nY\nd\n"
        );
        // An empty payload replaces the line with one empty line.
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["r2:"])), "a\n\nc\n");
        // An open-ended replace runs through EOF; a file without a trailing
        // newline keeps its shape.
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["r2-:X"])), "a\nX\n");
        assert_eq!(apply_ok("a\nb", &line_ops(&["r2:X"])), "a\nX");
    }

    #[test]
    fn replace_and_delete_on_empty_file_are_drift_class() {
        for raw in ["d1", "d1-", "r1:x"] {
            let err = apply_err("a.txt", "", &line_ops(&[raw]));
            assert!(err.contains("file is empty"), "{raw}: {err}");
            assert!(err.contains(EDIT_STALE_READ_MARK), "{raw}: {err}");
        }
    }

    #[test]
    fn crlf_files_keep_their_style() {
        assert_eq!(apply_ok("a\r\nb\r\nc\r\n", &line_ops(&["d2"])), "a\r\nc\r\n");
        assert_eq!(
            apply_ok("a\r\nb\r\nc\r\n", &line_ops(&["i1:X"])),
            "a\r\nX\r\nb\r\nc\r\n"
        );
        // A multi-line payload is re-emitted in the file's detected style.
        assert_eq!(
            apply_ok("a\r\nb\r\n", &line_ops(&["r2:X\nY"])),
            "a\r\nX\r\nY\r\n"
        );
    }

    #[test]
    fn payload_literal_backslash_n_is_denormalized() {
        // The double-escape safety net (mirrors line-range mode): a payload
        // with no real newlines but literal backslash-n text is denormalized.
        assert_eq!(
            apply_ok("a\nb\nc\n", &line_ops(&[r"r2:X\nY"])),
            "a\nX\nY\nc\n"
        );
    }

    #[test]
    fn no_change_replace_and_net_no_change_array_are_rejected() {
        let err = apply_err("a.txt", "a\nb\nc\n", &line_ops(&["r2:b"]));
        assert!(err.contains("produced no change"), "{err}");
        // Compensating ops that net out are rejected too.
        let err = apply_err("a.txt", "a\nb\nc\n", &line_ops(&["i1:X", "d2"]));
        assert!(err.contains("the ops produced no change"), "{err}");
    }

    #[test]
    fn mixed_anchor_and_line_ops_apply_in_order() {
        let values = vec![
            json!({"old_string": "fn a() {}", "new_string": "fn a2() {}"}),
            json!("d1"),
        ];
        assert_eq!(apply_ok("fn a() {}\nx\ny\n", &values), "x\ny\n");
    }

    #[test]
    fn line_numbers_refer_to_the_running_content() {
        // The second op sees the first op's result: d1 removes 'a', so the
        // old line 2 ('b') is now line 1.
        assert_eq!(apply_ok("a\nb\nc\n", &line_ops(&["d1", "d1"])), "c\n");
    }

    #[test]
    fn anchor_guards_still_apply_inside_ops() {
        let err = apply_err(
            "a.txt",
            "x\nx\n",
            &[json!({"old_string": "x", "new_string": "y"})],
        );
        assert!(err.contains("is ambiguous"), "{err}");
        let err = apply_err(
            "a.txt",
            "hello\n",
            &[json!({"old_string": "hullo", "new_string": "x"})],
        );
        assert!(err.contains("old_string not found in file"), "{err}");
        assert!(err.contains(EDIT_STALE_READ_MARK), "{err}");
    }

    #[test]
    fn validate_op_items_rejects_empty_and_no_op_anchors() {
        let ops = parse_ops(&[json!({"old_string": "", "new_string": "x"})]).expect("parse");
        let err = validate_op_items(&ops).unwrap_err().to_string();
        assert!(err.contains("empty old_string"), "{err}");
        let ops = parse_ops(&[json!({"old_string": "a", "new_string": "a"})]).expect("parse");
        let err = validate_op_items(&ops).unwrap_err().to_string();
        assert!(err.contains("old_string == new_string"), "{err}");
        // Line ops are unaffected by the anchor item checks.
        let ops = parse_ops(&line_ops(&["d1"])).expect("parse");
        assert!(validate_op_items(&ops).is_ok());
    }

    #[test]
    fn emission_artifact_checks_cover_line_payloads() {
        let err = apply_err("a.rs", "fn main() {}\n", &line_ops(&["i1:## heading"]));
        assert!(err.contains("emission artifact"), "{err}");
        let err = apply_err("a.rs", "fn main() {}\n", &line_ops(&["i1:if x {"]));
        assert!(err.contains("unbalanced delimiters"), "{err}");
        // Backlog 08d2125d: a positive delimiter delta is attributed to the
        // exact op(s) that caused it, with the call's before → after deficit
        // — the agent can rebalance in one shot instead of guessing.
        // (a) a lone unbalancing op names its op and the numbers.
        let err = apply_err("a.rs", "fn f() {\n    a();\n}\n", &line_ops(&["r3:    } else {"]));
        assert!(err.contains("unbalanced delimiters"), "{err}");
        assert!(err.contains("ops[0]"), "names the offender: {err}");
        assert!(err.contains("0 → 1"), "reports before → after: {err}");
        assert!(
            !err.contains("the payload was cut off"),
            "the ops variant must not assert truncation: {err}"
        );
        assert!(
            err.contains("either a truncated payload or a deliberately unbalanced restructure"),
            "the ops variant names both readings: {err}"
        );
        // The single-path shape keeps the truncation claim (no op indices).
        let err = validate_emission_artifacts_braces("a.rs", "fn f() {}\n", "fn new() {\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("the payload was cut off"), "{err}");
        // A payload ending inside an unterminated raw string names the cause
        // instead of printing usize::MAX (review note).
        let err = apply_err(
            "a.rs",
            "fn f() {}\n",
            &line_ops(&["r1:fn new() { let s = r#\"open"]),
        );
        assert!(err.contains("unterminated raw string"), "{err}");
        assert!(!err.contains("18446744073709551615"), "{err}");
        // (b) the same shape WITH a compensating deletion nets to zero.
        let (out, _) = apply(
            "a.rs",
            "fn f() {\n    match m {\n        1 => a(),\n    }\n}\n",
            &line_ops(&["r2:    if m == 1 {", "r4:    } else {", "d1"]),
        )
        .expect("a compensated array applies");
        assert_eq!(out, "    if m == 1 {\n        1 => a(),\n    } else {\n}\n");
        // (c) a genuinely truncated payload stays rejected.
        let err = apply_err("a.rs", "fn f() {}\n", &line_ops(&["r1:fn new() {"]));
        assert!(err.contains("unbalanced delimiters"), "{err}");
        assert!(err.contains("emission artifact"), "{err}");
        assert!(err.contains("0 → 1"), "{err}");
        // (d) only the offending op is named (3 ops, op 2 grows it).
        let values = vec![
            json!({"old_string": "a();", "new_string": "b();"}),
            json!("r3:    } else {"),
            json!({"old_string": "fn f()", "new_string": "fn g()"}),
        ];
        let err = apply_err("a.rs", "fn f() {\n    a();\n}\n", &values);
        assert!(err.contains("ops[1]"), "names op 2: {err}");
        assert!(!err.contains("ops[0]"), "op 1 is not blamed: {err}");
        assert!(!err.contains("ops[2]"), "op 3 is not blamed: {err}");
        assert!(err.contains("0 → 1"), "{err}");
    }

    /// The Rust brace-deficit lexer behind the emission-artifact guard: it must
    /// count REAL openers only — comments, strings, raw strings, char literals
    /// and lifetimes must not leak a brace into the balance — and report an
    /// unterminated raw string as the unbounded sentinel. The artifact tests
    /// above exercise it end to end on one path; this pins the lexical forms
    /// that path never produces (review-tool.md row 13).
    #[test]
    fn rust_brace_deficit_skips_comments_strings_and_char_literals() {
        // Plain balanced code is the baseline.
        assert_eq!(rust_brace_deficit("fn a() { let x = [1]; }\n"), 0);
        // Line and nested block comments hide their braces.
        assert_eq!(rust_brace_deficit("// { {\nfn a() {}\n"), 0);
        assert_eq!(rust_brace_deficit("/* { /* { } */ } */ fn a() {}"), 0);
        // Plain strings hide braces, escapes included (skipped in one step).
        assert_eq!(rust_brace_deficit("let s = \"{ \\\" }\";"), 0);
        // Raw strings hide braces for any hash count.
        assert_eq!(rust_brace_deficit(r##"let s = r#"{"#;"##), 0);
        // Char literals hide braces, including the one inside a unicode escape.
        assert_eq!(rust_brace_deficit("let c = '{';"), 0);
        assert_eq!(rust_brace_deficit("let c = '\\u{1F600}';"), 0);
        assert_eq!(rust_brace_deficit("let c = '\\'';"), 0);
        // Lifetimes and labels are not char literals, so their text is skipped
        // as identifiers and the braces around them still count.
        assert_eq!(rust_brace_deficit("fn a<'x>(v: &'x u8) -> &'x u8 { v }"), 0);
        assert_eq!(rust_brace_deficit("'outer: loop { break 'outer; }"), 0);
        // Real openers and mismatched closers still count.
        assert_eq!(rust_brace_deficit("{"), 1);
        assert_eq!(rust_brace_deficit("}"), 1);
        assert_eq!(rust_brace_deficit("{("), 2);
        assert_eq!(rust_brace_deficit("(]"), 1);
        assert_eq!(rust_brace_deficit("({"), 2);
        // An unterminated raw string is the sentinel, never a huge count.
        assert_eq!(rust_brace_deficit(r##"let s = r#"{"##), usize::MAX);
    }
}
