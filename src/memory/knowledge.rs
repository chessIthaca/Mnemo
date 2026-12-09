// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Knowledge records — typed semantic facts as markdown files on disk.
//!
//! A knowledge record is one file under `.coding/knowledge/<type>/`:
//!
//! ```text
//! .coding/knowledge/
//!   spec/2026-08-23-branch-strategy.md
//!   decision/2026-08-23-typed-records-as-files.md
//!   bug/2026-08-19-os-error-5-directory-read.md
//!   how/release-checklist.md
//! ```
//!
//! Format: optional TOML front matter between `+++` fences, then an
//! unbounded markdown body:
//!
//! ```text
//! +++
//! title = "Typed records as files"
//! status = "live"                      # live | superseded
//! supersedes = "2026-08-23-merge-bundles"
//! created = "2026-08-23"
//! sources = ["test:memory_write_records_sources_and_commit", "file:src/memory/knowledge.rs"]
//! commit = "<40-hex sha>"                # the HEAD it was written against
//! +++
//!
//! Body — the complete record of truth. Wiki-links ([[decision/other]],
//! [[plan/<id>]], [[review/<stem>]], repo-relative file paths) reference
//! related records instead of copying information into the memory.
//! ```
//!
//! Design invariants (mirroring the derived-record indexer):
//!
//! - **Files are the truth; the DB is an index.** Every record parses to a
//!   stable source key (`knowledge:<type>/<slug>`) whose UUIDv5 becomes the
//!   derived memory id — two worktrees that merged the same file converge on
//!   the same memory row with no data movement.
//! - **Graceful degradation.** A missing or unparseable front-matter block
//!   never fails the parse: the title falls back to the first heading (or
//!   first non-empty line) and `status` defaults to live. One bad file must
//!   never abort an index run.
//! - **Pointer-first.** The file body is unbounded; the derived digest built
//!   from it is budgeted and always carries the file path. `PLAN:` and
//!   `REVIEW:` records have their own file homes (`.coding/plans/`,
//!   `.coding/reviews/`) and are NOT knowledge files.
//! - **Provenance is checkable.** `sources` lists what the record came from as
//!   pointers a reader can CHECK ([`validate_sources`]: `commit:`, `test:`,
//!   `file:`, `plan:`, `review:`, `transcript:`), and `commit` is the project
//!   HEAD it was written against — so a later reader can see whether the code
//!   the record describes has moved on since. Sources never make a record
//!   plan-scoped: that judgement reads the body only (plan 466cf90e).
//! - **Wall-clock dates.** New records are stamped with the wall clock
//!   date; files already on disk never move a new record's date. The
//!   former `max(wall clock, newest on-disk date)` floor (added for the
//!   2026-09-01 stale-clock incident, backlog d7b2e722) copied one
//!   clock-ahead session's future dates (2027-01-11) onto every later
//!   record and was removed (plan ecf59f53).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::memory::types::MemoryRecordType;

/// The knowledge root under `.coding/` (`.coding/knowledge/`).
pub const KNOWLEDGE_DIR_NAME: &str = "knowledge";

/// The machine-tier knowledge root: `<config dir>/knowledge` (`~/.mnemo/
/// knowledge/` in a default install). Its `how/` and `decision/` records hold
/// for EVERY project on the machine, so each project indexes them read-only
/// into its own memory store (plan d3336a8a step 8).
pub fn machine_knowledge_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(KNOWLEDGE_DIR_NAME)
}

/// Maximum chars of the title part of a generated slug (the date prefix and
/// joining hyphen are extra). Keeps filenames a label, not a paragraph.
const SLUG_TITLE_MAX_CHARS: usize = 48;

/// How long a knowledge write waits for `git rev-parse HEAD` before it gives
/// up and leaves the `commit` stamp out (plan 466cf90e): a slow or hung git
/// must never block a write, and a missing stamp is never a write failure.
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The publication status carried in a knowledge file's front matter.
///
/// `Superseded` mirrors the memory store's supersede-not-delete history: the
/// file stays on disk (readable, diffable history), but the derived memory is
/// excluded from recall by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KnowledgeStatus {
    /// The record is current knowledge (the default).
    Live,
    /// The record was replaced by a successor (see `supersedes` on the
    /// successor's front matter); it is history, not live knowledge.
    Superseded,
}

impl KnowledgeStatus {
    /// Parse a status from its front-matter string form. Unknown values
    /// degrade to [`KnowledgeStatus::Live`] — an unparseable file must never
    /// lose its knowledge.
    pub fn from_str_or_live(s: &str) -> Self {
        match s.trim() {
            "superseded" => Self::Superseded,
            _ => Self::Live,
        }
    }
}

/// The `superseded_by` sentinel for a knowledge record whose front matter
/// says `status = "superseded"` but whose successor file is absent (deleted,
/// or still on another branch). A non-NULL `superseded_by` is what excludes
/// the derived row from recall/listing — the sentinel keeps such history out
/// of live knowledge without inventing a fake successor id.
pub const SUPERSEDED_SENTINEL: &str = "superseded";

/// What a `[[wiki-link]]` points at. The kind is derived from the target's
/// shape so links stay human-typed (no explicit kind syntax).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KnowledgeLinkKind {
    /// Another knowledge record: `spec/<slug>`, `decision/<slug>`,
    /// `bug/<slug>`, or `how/<slug>`.
    Knowledge,
    /// A plan file: `plan/<id>`.
    Plan,
    /// A review report: `review/<stem>`.
    Review,
    /// A repo-relative file path (e.g. `src/memory/mod.rs`) — source code or
    /// any other tracked file.
    File,
    /// Anything else — kept verbatim so unknown shapes survive a round-trip
    /// instead of being dropped.
    Other,
}

/// One `[[target]]` wiki-link extracted from a knowledge file body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeLink {
    /// The link target, verbatim (trimmed).
    pub target: String,
    /// The classified kind.
    pub kind: KnowledgeLinkKind,
}

/// A parsed knowledge record — one file under `.coding/knowledge/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeRecord {
    /// The record type, derived from the subdirectory (`spec/` → `Spec`, …).
    pub record_type: MemoryRecordType,
    /// The file stem — the record's stable, human-readable identity
    /// (`2026-08-23-typed-records-as-files`).
    pub slug: String,
    /// The record path relative to the knowledge root
    /// (`decision/2026-08-23-typed-records-as-files.md`).
    pub rel_path: String,
    /// The bare title from front matter (no typed prefix — the digest adds
    /// `SPEC:` etc.). Falls back to the first heading or content line.
    pub title: String,
    /// Publication status from front matter (default live).
    pub status: KnowledgeStatus,
    /// The slug of the record this one replaces, when set on the successor.
    /// History flows successor → predecessor; the indexer flips it into
    /// `superseded_by` on the predecessor's derived memory.
    pub supersedes: Option<String>,
    /// The creation date from front matter (`YYYY-MM-DD`), when present.
    pub created: Option<String>,
    /// What shows the record is true — a test name, a file and line, a run,
    /// or that the user said so (plan 373dec00). Optional: records written
    /// before the field existed parse as `None` and keep their exact bytes.
    pub evidence: Option<String>,
    /// Where the record came from — pointers a reader can CHECK, each one of
    /// `commit:<sha>`, `test:<name>`, `file:<path>[:line]`, `plan:<id>`,
    /// `review:<path>`, `transcript:<worker>#<seq>` (see
    /// [`validate_sources`]). Empty for records written before the field
    /// existed, and for those whose origin was never stated (plan 466cf90e).
    /// Sources are NOT plan references: plan-scope judgement reads the body.
    pub sources: Vec<String>,
    /// The project HEAD commit the record was written against, when git was
    /// available at write time. The memory health pass counts commits to the
    /// cited files since this one (plan 466cf90e).
    pub commit: Option<String>,
    /// The markdown body after the front matter (unbounded, verbatim).
    pub body: String,
    /// Wiki-links extracted from the body.
    pub links: Vec<KnowledgeLink>,
}

impl KnowledgeRecord {
    /// The stable source key for this record — the same shape as the
    /// indexer's other source families (`plan:<stem>`, `review:<stem>`).
    /// The derived memory id is the UUIDv5 of this key, so two worktrees
    /// holding the same file derive the same memory row.
    pub fn source_key(&self) -> String {
        format!(
            "{}:{}/{}",
            KNOWLEDGE_DIR_NAME,
            self.record_type.as_str(),
            self.slug
        )
    }

    /// The digest title — the typed prefix plus the bare title
    /// (e.g. `DECISION: typed records as files`). Records are constructed
    /// only for knowledge types, so the prefix is always present; the
    /// fallback keeps the method total regardless.
    pub fn typed_title(&self) -> String {
        format!(
            "{} {}",
            title_prefix(self.record_type).unwrap_or("RECORD:"),
            self.title
        )
    }

    /// The pointer line every derived digest carries — the file is the truth,
    /// the digest must never lose the path to it.
    pub fn pointer_line(&self) -> String {
        format!(
            "path .coding/{}/{}/{}.md",
            KNOWLEDGE_DIR_NAME,
            self.record_type.as_str(),
            self.slug
        )
    }
}

/// The typed-title prefix for a knowledge record type
/// (`Spec` → `"SPEC:"`). `None` for types without a knowledge home
/// (`Plan`, `Review`, `None`).
pub fn title_prefix(record_type: MemoryRecordType) -> Option<&'static str> {
    match record_type {
        MemoryRecordType::Spec => Some("SPEC:"),
        MemoryRecordType::Decision => Some("DECISION:"),
        MemoryRecordType::Bug => Some("BUG:"),
        MemoryRecordType::How => Some("HOW:"),
        MemoryRecordType::Plan | MemoryRecordType::Review | MemoryRecordType::None => None,
    }
}

/// Map a knowledge subdirectory name to its record type. Only the four
/// knowledge types map (`spec`/`decision`/`bug`/`how`); `plan`, `review`,
/// and anything else return `None` — those records have their own file homes.
pub fn record_type_for_dir(dir: &str) -> Option<MemoryRecordType> {
    match MemoryRecordType::from_str_opt(dir) {
        Some(t) if dir_for_record_type(t).is_some() => Some(t),
        _ => None,
    }
}

/// Map a record type to its knowledge subdirectory name. `None` for types
/// without a knowledge home (`Plan`, `Review`, `None`).
pub fn dir_for_record_type(record_type: MemoryRecordType) -> Option<&'static str> {
    match record_type {
        MemoryRecordType::Spec
        | MemoryRecordType::Decision
        | MemoryRecordType::Bug
        | MemoryRecordType::How => Some(record_type.as_str()),
        MemoryRecordType::Plan | MemoryRecordType::Review | MemoryRecordType::None => None,
    }
}

/// Build the slug for a new record: `<YYYY-MM-DD>-<kebab-title>`. ASCII
/// letters lowercase, everything else collapses to single hyphens; the title
/// part caps at [`SLUG_TITLE_MAX_CHARS`] chars (char-boundary safe); an empty
/// result (a title with no ASCII letters) falls back to `record`.
pub fn slug_for(title: &str, date: &str) -> String {
    let mut part = String::with_capacity(SLUG_TITLE_MAX_CHARS + 8);
    let mut last_hyphen = true; // suppress leading + collapsed hyphens
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            part.push(ch.to_ascii_lowercase());
            last_hyphen = false;
        } else if !last_hyphen {
            part.push('-');
            last_hyphen = true;
        }
    }
    while part.ends_with('-') {
        part.pop();
    }
    let part: String = part.chars().take(SLUG_TITLE_MAX_CHARS).collect();
    let part = part.trim_end_matches('-');
    if part.is_empty() {
        format!("{date}-record")
    } else {
        format!("{date}-{part}")
    }
}

/// The leading `YYYY-MM-DD` of a slug, when it looks like a date — the
/// fallback record creation date when front matter omits `created`.
pub fn date_from_slug(slug: &str) -> Option<&str> {
    let head = slug.get(0..10)?;
    let bytes = head.as_bytes();
    let shaped = bytes.len() == 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit);
    if shaped && slug.len() > 10 && slug.as_bytes()[10] == b'-' {
        Some(head)
    } else {
        None
    }
}

/// Parse one knowledge file. `rel_path` is the path under the knowledge root
/// (`decision/<slug>.md`); the record type comes from its first component.
///
/// Returns `None` when the path is not a knowledge shape (unknown type dir or
/// non-`.md` extension). Never fails on content — front matter that is
/// missing or unparseable degrades to defaults (see the module docs).
pub fn parse_file(rel_path: &str, contents: &str) -> Option<KnowledgeRecord> {
    let (dir, file) = rel_path.split_once('/')?;
    let record_type = record_type_for_dir(dir)?;
    let slug = file.strip_suffix(".md")?.to_string();

    // A leading UTF-8 byte-order mark (Windows tools write one) would hide
    // the `+++` front-matter fence; drop only that first character.
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let (front, body) = split_front_matter(contents);
    // Unparseable TOML degrades to defaults — one bad block must never fail
    // the whole record (mirrors the indexer's per-file error containment).
    let front = front
        .as_deref()
        .and_then(|text| toml::from_str::<FrontMatter>(text).ok());
    let title = front
        .as_ref()
        .and_then(|f| {
            let t = f.title.as_deref()?.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
        .unwrap_or_else(|| title_from_body(&body, &slug));
    let status = front
        .as_ref()
        .and_then(|f| f.status.as_deref())
        .map(KnowledgeStatus::from_str_or_live)
        .unwrap_or(KnowledgeStatus::Live);
    let supersedes = front.as_ref().and_then(|f| {
        let s = f.supersedes.as_deref()?.trim();
        (!s.is_empty()).then(|| s.to_string())
    });
    let created = front
        .as_ref()
        .and_then(|f| {
            let c = f.created.as_deref()?.trim();
            (!c.is_empty()).then(|| c.to_string())
        })
        .or_else(|| date_from_slug(&slug).map(str::to_string));
    let evidence = front.as_ref().and_then(|f| {
        let e = f.evidence.as_deref()?.trim();
        (!e.is_empty()).then(|| e.to_string())
    });
    // Parsing REPAIRS provenance, it never refuses it: a hand-edited file with
    // a blank or duplicated entry must still load (graceful degradation). The
    // write path is where an unknown form is refused ([`validate_sources`]).
    let sources = normalize_sources(front.as_ref().and_then(|f| f.sources.as_deref()));
    let commit = front.as_ref().and_then(|f| {
        let c = f.commit.as_deref()?.trim();
        (!c.is_empty()).then(|| c.to_string())
    });

    Some(KnowledgeRecord {
        record_type,
        links: extract_links(&body),
        rel_path: rel_path.to_string(),
        slug,
        title,
        status,
        supersedes,
        created,
        evidence,
        sources,
        commit,
        body,
    })
}

/// The front-matter fields a knowledge file may carry. Every field optional;
/// unknown keys are ignored (serde's default) so the format can grow without
/// breaking older parses.
#[derive(Debug, Default, Deserialize)]
struct FrontMatter {
    title: Option<String>,
    status: Option<String>,
    supersedes: Option<String>,
    created: Option<String>,
    evidence: Option<String>,
    /// Where the record came from (plan 466cf90e) — a TOML array, omitted
    /// entirely when empty.
    sources: Option<Vec<String>>,
    /// The project HEAD the record was written against (plan 466cf90e).
    commit: Option<String>,
}

/// Split a file into (optional front-matter TOML text, body). Front matter is
/// a leading `+++` line closed by the NEXT `+++` line (CRLF-tolerant). A file
/// without a leading fence — or with an unclosed one — is all body.
fn split_front_matter(contents: &str) -> (Option<String>, String) {
    let lines: Vec<&str> = contents.lines().collect();
    if lines.first().copied().map(str::trim_end) != Some("+++") {
        return (None, contents.trim().to_string());
    }
    // The closing fence: the first later line that trims to `+++`.
    let Some(close) = lines[1..]
        .iter()
        .position(|l| l.trim_end() == "+++")
        .map(|i| i + 1)
    else {
        // Unclosed fence: treat the whole file as body (graceful degradation).
        return (None, contents.trim().to_string());
    };
    let toml_text = lines[1..close].join("\n");
    let body = lines[close + 1..].join("\n").trim().to_string();
    (Some(toml_text), body)
}

/// The degraded title: the first `#` heading, else the first non-empty
/// non-heading line, else the slug.
fn title_from_body(body: &str, slug: &str) -> String {
    body.lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("# "))
        .map(|h| h.trim().to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string)
        })
        .unwrap_or_else(|| slug.to_string())
}

/// Extract `[[target]]` wiki-links from a text, in order of appearance.
/// Empty and whitespace-only targets are skipped; a lone `[[` without a
/// closing `]]` ends the scan. Links are extracted everywhere in the body —
/// including code blocks — by design (a link in an example is still a link).
pub fn extract_links(text: &str) -> Vec<KnowledgeLink> {
    let mut links = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else { break };
        let target = after[..end].trim();
        if !target.is_empty() {
            links.push(classify_link(target));
        }
        rest = &after[end + 2..];
    }
    links
}

/// Classify a link target by its shape (see [`KnowledgeLinkKind`]).
fn classify_link(target: &str) -> KnowledgeLink {
    let kind = if target.starts_with("plan/") {
        KnowledgeLinkKind::Plan
    } else if target.starts_with("review/") {
        KnowledgeLinkKind::Review
    } else if target.starts_with("spec/")
        || target.starts_with("decision/")
        || target.starts_with("bug/")
        || target.starts_with("how/")
    {
        KnowledgeLinkKind::Knowledge
    } else if target.contains('/') || target.contains('.') {
        KnowledgeLinkKind::File
    } else {
        KnowledgeLinkKind::Other
    };
    KnowledgeLink {
        target: target.to_string(),
        kind,
    }
}

// ── File-backed writer ─────────────────────────────────────────────────────

/// Apply a targeted, unambiguous repair to a record body (backlog 488248ce):
/// the in-tool way to fix stray text in a knowledge record — the file tools
/// refuse `.coding/knowledge/**` by design, and a full-body rewrite
/// ([`KnowledgeStore::update`]) is transcription-risky for long records.
///
/// Refuses an empty `find`, a `find` that is absent, a `find` that occurs
/// more than once (the repair must be unambiguous — widen the substring), and
/// a replacement that would leave the body empty. Returns the repaired body.
pub fn replace_unique(body: &str, find: &str, replace_with: &str) -> Result<String> {
    if find.trim().is_empty() {
        return Err(Error::Memory(
            "replace: the find text is empty — pass the exact text to replace".into(),
        ));
    }
    match body.matches(find).count() {
        0 => Err(Error::Memory(format!(
            "replace: the find text {find:?} is not present in the record body — nothing changed"
        ))),
        1 => {
            let repaired = body.replacen(find, replace_with, 1);
            if repaired.trim().is_empty() {
                return Err(Error::Memory(
                    "replace: refused — the replacement would empty the record body".into(),
                ));
            }
            Ok(repaired)
        }
        n => Err(Error::Memory(format!(
            "replace: the find text occurs {n} times — widen it to a unique substring"
        ))),
    }
}

/// The source pointer forms a knowledge record may carry, in the order the
/// refusal message names them (plan 466cf90e). Each is `<prefix>:<value>`
/// with a non-empty value: `commit:<sha>`, `test:<name>`,
/// `file:<path>[:line]`, `plan:<id>`, `review:<path>`,
/// `transcript:<worker>#<seq>`.
pub const SOURCE_FORMS: [&str; 6] = [
    "commit:<sha>",
    "test:<name>",
    "file:<path>[:line]",
    "plan:<id>",
    "review:<path>",
    "transcript:<worker>#<seq>",
];

/// Validate and normalize a record's `sources`: trim each entry, drop the
/// duplicates (order kept), and REFUSE anything that is not one of
/// [`SOURCE_FORMS`] with a non-empty value after the colon.
///
/// A source is a pointer a reader can CHECK — the memory health pass later
/// resolves it (`test:foo` still in the tree? `file:src/a.rs` still on disk?
/// `commit:<sha>` still in history?) — so a free-text or URL-shaped entry is a
/// mistake worth refusing while the writer still knows better, instead of
/// storing a pointer nothing can follow (plan 466cf90e). An empty entry names
/// nothing and is refused for the same reason.
///
/// The error is a plain `String` (the tool surfaces it verbatim as a
/// `ToolResult::error`) and always names the accepted forms.
pub fn validate_sources(sources: &[String]) -> std::result::Result<Vec<String>, String> {
    let forms = SOURCE_FORMS.join(", ");
    let mut out: Vec<String> = Vec::new();
    for raw in sources {
        let source = raw.trim();
        if source.is_empty() {
            return Err(format!(
                "a source is empty — a source is a pointer a reader can check, one of: {forms}"
            ));
        }
        let Some((prefix, value)) = source.split_once(':') else {
            return Err(format!(
                "unknown source \"{source}\" — sources are pointers a reader can check, \
                 one of: {forms}"
            ));
        };
        let known = SOURCE_FORMS
            .iter()
            .any(|form| form.split_once(':').map(|(p, _)| p) == Some(prefix));
        if !known {
            return Err(format!(
                "unknown source \"{source}\" — sources are pointers a reader can check, \
                 one of: {forms}"
            ));
        }
        if value.trim().is_empty() {
            return Err(format!(
                "source \"{source}\" names nothing after the colon — the form is \
                 <prefix>:<value>, one of: {forms}"
            ));
        }
        if out.iter().any(|kept| kept == source) {
            continue;
        }
        out.push(source.to_string());
    }
    Ok(out)
}

/// Trim, drop blanks and drop duplicates (order kept) from the sources a file
/// already carries. Parsing repairs — it never refuses — because a hand-edited
/// or older file must always load (graceful degradation); [`validate_sources`]
/// is the write-time refusal.
fn normalize_sources(raw: Option<&[String]>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for source in raw.unwrap_or(&[]).iter().map(|s| s.trim()) {
        if source.is_empty() || out.iter().any(|kept| kept == source) {
            continue;
        }
        out.push(source.to_string());
    }
    out
}

/// Front matter rendered back to TOML for file rewrites. Only the fields
/// that apply are emitted, in a stable order (title, supersedes, created,
/// evidence, sources, commit, then status — the status default `live` is
/// omitted since the parser defaults to it, and `sources`/`commit` are
/// omitted entirely when empty, so an old record's bytes barely move).
fn render_front_matter(
    title: &str,
    status: KnowledgeStatus,
    supersedes: Option<&str>,
    created: Option<&str>,
    evidence: Option<&str>,
    sources: &[String],
    commit: Option<&str>,
) -> String {
    fn escape(s: &str) -> String {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', " ")
    }
    let mut out = String::from("+++\n");
    out.push_str(&format!("title = \"{}\"\n", escape(title)));
    if let Some(s) = supersedes {
        out.push_str(&format!("supersedes = \"{}\"\n", escape(s)));
    }
    if let Some(c) = created {
        out.push_str(&format!("created = \"{}\"\n", escape(c)));
    }
    if let Some(e) = evidence {
        out.push_str(&format!("evidence = \"{}\"\n", escape(e)));
    }
    if !sources.is_empty() {
        let list: Vec<String> = sources
            .iter()
            .map(|s| format!("\"{}\"", escape(s)))
            .collect();
        out.push_str(&format!("sources = [{}]\n", list.join(", ")));
    }
    if let Some(c) = commit {
        out.push_str(&format!("commit = \"{}\"\n", escape(c)));
    }
    if status == KnowledgeStatus::Superseded {
        out.push_str("status = \"superseded\"\n");
    }
    out.push_str("+++\n");
    out
}

/// The file-backed writer for typed semantic records — the reverse of
/// [`parse_file`]. The memory tools (`memory_write` / `memory_supersede` /
/// `memory_update` / `memory_delete`) drive it when they touch a knowledge
/// record; the finished-plan captures route through it too.
///
/// Files are the truth: a write creates
/// `.coding/knowledge/<type>/<date>-<slug>.md` with front matter + an
/// unbounded body, and the derived memory row comes from the indexer. The
/// writer never touches the DB — the caller re-indexes the changed file(s)
/// afterwards (see
/// [`reindex_knowledge_files`](crate::memory::indexer::reindex_knowledge_files)).
pub struct KnowledgeStore {
    /// `.coding/knowledge/` — resolved from the project root — or
    /// `<config dir>/knowledge/` for the machine tier.
    knowledge_dir: PathBuf,
    /// Clock for the `YYYY-MM-DD` created prefix (tests pin it).
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    /// Serializes the read-modify-write of a supersede (two files change in
    /// one operation).
    lock: Mutex<()>,
    /// The MACHINE knowledge tier (plan d3336a8a step 8): every instance on
    /// the machine shares this corpus, so a new file carries a random
    /// `-<4 hex>` suffix (never the numeric dedup that two processes can
    /// race) and every file write is atomic (temp file + rename), so a
    /// reader in another instance never sees a half-written record.
    machine: bool,
}

impl KnowledgeStore {
    /// The project root this store belongs to: a knowledge dir at
    /// `<root>/.coding/knowledge` resolves to `<root>`. `None` for any other
    /// home — the machine tier lives under the config dir and belongs to no
    /// project — so a write there never stamps a commit it cannot know
    /// (plan 466cf90e).
    pub fn project_root(&self) -> Option<PathBuf> {
        let coding = self.knowledge_dir.parent()?;
        if coding.file_name()? != ".coding" {
            return None;
        }
        coding.parent().map(Path::to_path_buf)
    }

    /// The project's HEAD commit — the revision a record written now was
    /// written against (plan 466cf90e).
    ///
    /// `None` when git is unavailable, the project root is not a repository
    /// (a test fixture worth a knowledge file, a plain folder), or git does
    /// not answer within [`GIT_TIMEOUT`]: a missing stamp is never a write
    /// failure, only a record without a staleness baseline. Readers of the
    /// stamp treat `None` as "no baseline", never as "up to date".
    fn head_commit(&self) -> Option<String> {
        let root = self.project_root()?;
        let mut child = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "HEAD"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let deadline = std::time::Instant::now() + GIT_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        let out = child.wait_with_output().ok()?;
        if !out.status.success() {
            return None;
        }
        let sha = String::from_utf8_lossy(&out.stdout)
            .trim()
            .to_ascii_lowercase();
        (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha)
    }

    /// Create a store rooted at the knowledge dir, with the wall clock.
    pub fn new(knowledge_dir: impl Into<PathBuf>) -> Self {
        Self::with_clock(knowledge_dir, || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
        })
    }

    /// Create the MACHINE-tier store rooted at `<config dir>/knowledge/`
    /// (see [`machine_knowledge_dir`]): its files are shared by every Mnemo2
    /// instance on the machine, so new names carry a random suffix and every
    /// write is atomic.
    pub fn new_machine(knowledge_dir: impl Into<PathBuf>) -> Self {
        Self::with_clock_machine(knowledge_dir, || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
        })
    }

    /// The knowledge root directory (`.coding/knowledge/` or the machine
    /// tier's `<config dir>/knowledge/`).
    pub fn dir(&self) -> &Path {
        &self.knowledge_dir
    }

    /// Whether this store backs the machine-wide tier rather than a single
    /// project's corpus.
    pub fn is_machine(&self) -> bool {
        self.machine
    }

    /// Create a store with a fixed clock (deterministic tests).
    pub fn with_clock(
        knowledge_dir: impl Into<PathBuf>,
        now: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            knowledge_dir: knowledge_dir.into(),
            now: Box::new(now),
            lock: Mutex::new(()),
            machine: false,
        }
    }

    /// [`Self::with_clock`] for the machine tier (fixed clock, shared
    /// corpus — see [`Self::new_machine`]).
    pub fn with_clock_machine(
        knowledge_dir: impl Into<PathBuf>,
        now: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            knowledge_dir: knowledge_dir.into(),
            now: Box::new(now),
            lock: Mutex::new(()),
            machine: true,
        }
    }

    /// Write one knowledge file. The machine tier writes ATOMICALLY — a temp
    /// file in the same directory, then a rename — because every instance on
    /// the machine reads that corpus and a reader must never observe a
    /// half-written record; a project store keeps its historical direct
    /// write (unchanged behaviour).
    fn write_file(&self, path: &Path, contents: String) -> Result<()> {
        if !self.machine {
            std::fs::write(path, contents)?;
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("record");
        let tmp = path.with_file_name(format!(
            ".{name}.tmp-{}-{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        if let Err(e) = crate::durable::write_synced(&tmp, contents.as_bytes()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        crate::durable::sync_parent_dir(path);
        Ok(())
    }

    /// The suffix a machine-tier NEW file carries: four random hex chars.
    /// The numeric `-2`/`-3` dedup of the project tier is a check-then-write
    /// race two PROCESSES can lose (both pick `-1`, one silently clobbers the
    /// other); a machine corpus is written by several instances at once, so
    /// its new names are random instead (plan d3336a8a step 8).
    fn machine_suffix() -> String {
        Uuid::new_v4().simple().to_string()[..4].to_string()
    }

    /// The rel path for a NEW file in `dir` with slug `base`: the machine
    /// tier appends a random [`Self::machine_suffix`], the project tier keeps
    /// the numeric `-2`/`-3` dedup suffix (unchanged behaviour).
    fn new_file_rel(&self, dir: &str, base: &str) -> String {
        if self.machine {
            loop {
                let rel = format!("{dir}/{base}-{}.md", Self::machine_suffix());
                if !self.knowledge_dir.join(&rel).exists() {
                    return rel;
                }
            }
        }
        for n in 1u32.. {
            let slug = if n == 1 {
                base.to_string()
            } else {
                format!("{base}-{n}")
            };
            let rel = format!("{dir}/{slug}.md");
            if !self.knowledge_dir.join(&rel).exists() {
                return rel;
            }
        }
        unreachable!("the loop always returns or the filesystem is exhausted")
    }

    /// The front-matter title for a record: the record type's typed prefix
    /// stripped (e.g. `"DECISION: x"` → `"x"`). The derived digest's
    /// [`KnowledgeRecord::typed_title`] adds the prefix back, so a prefixed
    /// title written verbatim would double-prefix ("DECISION: DECISION: x")
    /// and pollute the slug. Titles without the record's own prefix pass
    /// through unchanged (a different record's prefix is left alone — the
    /// file's directory, not the title, is the record's type).
    fn bare_title(title: &str, record_type: MemoryRecordType) -> String {
        match title_prefix(record_type) {
            Some(prefix) => match title.strip_prefix(prefix) {
                Some(rest) => rest.trim_start().to_string(),
                None => title.to_string(),
            },
            None => title.to_string(),
        }
    }

    /// The date stamped on NEW records: the wall clock date.
    ///
    /// Files already on disk never move a new record's date. The former
    /// `max(wall clock, newest on-disk artifact date)` floor (added for the
    /// 2026-09-01 stale-clock exports, backlog d7b2e722) had the opposite
    /// failure: one session running on a clock set ahead (2027-01-11)
    /// wrote hundreds of future-dated files, and the floor then copied
    /// that future date onto EVERY later record (plan ecf59f53). A stale
    /// clock now back-dates at most one session's records; a
    /// future-dated file pins nothing.
    fn stamped_date(&self) -> String {
        fmt_date((self.now)())
    }

    /// Write a new live knowledge record: `<type>/<date>-<slug>.md`.
    /// `record_type` must be one of the four knowledge types (SPEC /
    /// DECISION / BUG / HOW) — anything else errors. Returns the rel path
    /// (with `.md`), e.g. `decision/2026-08-23-typed-records.md`. The body
    /// is stored verbatim; the front matter carries the title, `created`,
    /// and `live` status. A slug collision (same date + title already on
    /// disk) suffixes `-2`, `-3`, … so a rewrite never clobbers history;
    /// the MACHINE tier appends a random `-<4 hex>` instead, because several
    /// instances write that corpus at once (see [`Self::new_machine`]).
    pub fn write(&self, record_type: MemoryRecordType, title: &str, body: &str) -> Result<String> {
        self.write_with_evidence(record_type, title, body, None)
    }

    /// [`Self::write`] with the record's evidence. `evidence` is trimmed and
    /// a blank one is no evidence at all. Nothing is refused for lacking it:
    /// an unevidenced record is still written, it is just flagged as
    /// unconfirmed when it comes back from search (plan 373dec00 step 4).
    pub fn write_with_evidence(
        &self,
        record_type: MemoryRecordType,
        title: &str,
        body: &str,
        evidence: Option<&str>,
    ) -> Result<String> {
        self.write_with_sources(record_type, title, body, evidence, &[])
    }

    /// [`Self::write_with_evidence`] with the record's SOURCES — the pointers
    /// back to what it came from (plan 466cf90e). Each source must be one of
    /// [`SOURCE_FORMS`] with a non-empty value (see [`validate_sources`]) or
    /// the write is refused. The file also carries the project HEAD `commit`,
    /// stamped automatically, so the health pass can later count what changed
    /// since the record was written.
    ///
    /// The stamp is taken BEFORE the store lock: a slow git must never
    /// serialize (or stall) the other writers.
    pub fn write_with_sources(
        &self,
        record_type: MemoryRecordType,
        title: &str,
        body: &str,
        evidence: Option<&str>,
        sources: &[String],
    ) -> Result<String> {
        let evidence = evidence.map(str::trim).filter(|e| !e.is_empty());
        let sources = validate_sources(sources).map_err(Error::Memory)?;
        let commit = self.head_commit();
        let dir = dir_for_record_type(record_type).ok_or_else(|| {
            Error::Memory(format!(
                "record type '{record_type}' has no knowledge home (spec/decision/bug/how only)"
            ))
        })?;
        // The front-matter title is BARE (no typed prefix) — `typed_title()`
        // adds the prefix back on the digest side (see `bare_title`).
        let title = Self::bare_title(title, record_type);
        let _guard = self
            .lock
            .lock()
            .map_err(|_| Error::Memory("knowledge lock poisoned".into()))?;
        let date = self.stamped_date();
        let base = slug_for(&title, &date);
        let rel = self.new_file_rel(dir, &base);
        let path = self.knowledge_dir.join(&rel);
        std::fs::create_dir_all(path.parent().unwrap())?;
        let file = format!(
            "{}\n{}\n",
            render_front_matter(
                &title,
                KnowledgeStatus::Live,
                None,
                Some(&date),
                evidence,
                &sources,
                commit.as_deref()
            ),
            body
        );
        self.write_file(&path, file)?;
        Ok(rel)
    }

    /// Idempotent write keyed by an explicit slug: create (or overwrite)
    /// `dir/<slug>.md`. Unlike [`Self::write`] this is stable across calls
    /// with the same slug — used by the finish auto-capture, where the plan
    /// id is the record's identity (a re-finish must address the same file,
    /// never create a `-2` duplicate).
    pub fn write_at(
        &self,
        record_type: MemoryRecordType,
        slug: &str,
        title: &str,
        body: &str,
    ) -> Result<String> {
        let dir = dir_for_record_type(record_type).ok_or_else(|| {
            Error::Memory(format!(
                "record type '{record_type}' has no knowledge home (spec/decision/bug/how only)"
            ))
        })?;
        // The front-matter title is BARE (no typed prefix) — see `bare_title`.
        let title = Self::bare_title(title, record_type);
        // A re-finish rewrites the same record: keep the evidence AND the
        // provenance already on file (a rewrite must not silently un-confirm
        // the record or drop the pointers back to what it came from). A new
        // file stamps the current HEAD (plan 466cf90e). The stamp is taken
        // before the lock, so a slow git never serializes the writers.
        let head = self.head_commit();
        let _guard = self
            .lock
            .lock()
            .map_err(|_| Error::Memory("knowledge lock poisoned".into()))?;
        let rel = format!("{dir}/{slug}.md");
        let path = self.knowledge_dir.join(&rel);
        std::fs::create_dir_all(path.parent().unwrap())?;
        let created = date_from_slug(slug)
            .map(str::to_string)
            .or_else(|| Some(self.stamped_date()));
        let previous = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| parse_file(&rel, &text));
        let evidence = previous.as_ref().and_then(|record| record.evidence.clone());
        let sources = previous
            .as_ref()
            .map(|record| record.sources.clone())
            .unwrap_or_default();
        let commit = previous
            .as_ref()
            .and_then(|record| record.commit.clone())
            .or(head);
        let file = format!(
            "{}\n{}\n",
            render_front_matter(
                &title,
                KnowledgeStatus::Live,
                None,
                created.as_deref(),
                evidence.as_deref(),
                &sources,
                commit.as_deref()
            ),
            body
        );
        self.write_file(&path, file)?;
        Ok(rel)
    }

    /// Update a record's file in place (title and/or body). The slug (the
    /// record's identity) is preserved even when the title changes — the
    /// front-matter title moves, the file name does not. Returns the rel
    /// path (unchanged).
    ///
    /// Digest-shape guard (backlog 63f882c9): a body that is strictly
    /// shorter than the current one AND ends in a knowledge-path pointer
    /// line is a row digest, not a replacement body — it is REFUSED (the
    /// file is the truth; the derived row re-indexes from it). See
    /// [`Self::looks_like_row_digest`].
    pub fn update(
        &self,
        rel_path: &str,
        new_title: Option<&str>,
        new_body: Option<&str>,
        new_evidence: Option<&str>,
    ) -> Result<String> {
        self.update_with_sources(rel_path, new_title, new_body, new_evidence, None)
    }

    /// [`Self::update`] with the record's SOURCES (plan 466cf90e): `Some`
    /// REPLACES the list (an empty slice clears it), `None` keeps the file's
    /// current one. The `commit` stamp is untouched either way — it records
    /// the HEAD the record was WRITTEN against, not when it was last edited.
    pub fn update_with_sources(
        &self,
        rel_path: &str,
        new_title: Option<&str>,
        new_body: Option<&str>,
        new_evidence: Option<&str>,
        new_sources: Option<&[String]>,
    ) -> Result<String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| Error::Memory("knowledge lock poisoned".into()))?;
        let path = self.knowledge_dir.join(rel_path);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| Error::Memory(format!("knowledge update: {}: {e}", rel_path)))?;
        let record = parse_file(rel_path, &text).ok_or_else(|| {
            Error::Memory(format!(
                "knowledge update: {}: not a knowledge record",
                rel_path
            ))
        })?;
        // Digest-shape guard (backlog 63f882c9): a row digest — condensed,
        // pointer-first — must never replace the file's body: the detail
        // the pointer points at would be destroyed (2027-01-09 incident:
        // a full spec collapsed to a one-paragraph digest).
        if let Some(body) = new_body {
            if Self::looks_like_row_digest(body, &record.body) {
                return Err(Error::Memory(format!(
                    "refused: the new content looks like a row digest (shorter than the file \
                     body + a knowledge-path pointer tail) — .coding/knowledge/{rel_path} is \
                     the truth and carries the full detail; pass the full corrected body to \
                     replace it, or append a dated amendment paragraph — the derived row \
                     re-indexes from the file either way"
                )));
            }
        }
        // A caller-supplied title is stored BARE (no typed prefix) — the
        // record's own type is authoritative (see `bare_title`).
        let title = match new_title {
            Some(t) => Self::bare_title(t, record.record_type),
            None => record.title.clone(),
        };
        let body = new_body.unwrap_or(&record.body);
        // `None` (or a blank string) keeps the record's current evidence —
        // an update that says nothing about evidence must not erase it.
        let evidence = new_evidence
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_string)
            .or_else(|| record.evidence.clone());
        let sources = match new_sources {
            Some(list) => validate_sources(list).map_err(Error::Memory)?,
            None => record.sources.clone(),
        };
        let file = format!(
            "{}\n{}\n",
            render_front_matter(
                &title,
                record.status,
                record.supersedes.as_deref(),
                record.created.as_deref(),
                evidence.as_deref(),
                &sources,
                record.commit.as_deref()
            ),
            body
        );
        self.write_file(&path, file)?;
        Ok(rel_path.to_string())
    }

    /// Repair stray text in a record body in place (backlog 488248ce): the
    /// unique-substring rule of [`replace_unique`] is enforced, then the file
    /// is rewritten with its front matter re-rendered exactly as
    /// [`Self::update`] does. Returns the number of replacements (always 1).
    ///
    /// Body-only — `find` is matched against the record body, never the
    /// machine-rendered front matter. Refuses unknown rel paths, non-records
    /// and superseded records (history is never edited, as in [`Self::amend`]).
    ///
    /// Deliberately not behind [`Self::looks_like_row_digest`], the guard
    /// [`Self::update`] consults: that guard stops a condensed row digest from
    /// REPLACING a body, while a unique-substring replacement cannot do so
    /// *silently* — the caller must spell out the exact text it removes (a
    /// paraphrase matches nothing) — and a repair that SHRINKS a record
    /// (collapsing a doubled amendment heading, the 2027-01-14 incident) would
    /// otherwise be refused whenever the body ends in a `.coding/knowledge/…md`
    /// pointer tail.
    pub fn replace_in_body(&self, rel_path: &str, find: &str, replace_with: &str) -> Result<u64> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| Error::Memory("knowledge lock poisoned".into()))?;
        let path = self.knowledge_dir.join(rel_path);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| Error::Memory(format!("knowledge replace: {}: {e}", rel_path)))?;
        let record = parse_file(rel_path, &text).ok_or_else(|| {
            Error::Memory(format!(
                "knowledge replace: {}: not a knowledge record",
                rel_path
            ))
        })?;
        if record.status == KnowledgeStatus::Superseded {
            return Err(Error::Memory(format!(
                "knowledge replace: {}: record is superseded — history is never edited",
                rel_path
            )));
        }
        let body = replace_unique(&record.body, find, replace_with)?;
        let file = format!(
            "{}\n{}\n",
            render_front_matter(
                &record.title,
                record.status,
                record.supersedes.as_deref(),
                record.created.as_deref(),
                record.evidence.as_deref(),
                &record.sources,
                record.commit.as_deref()
            ),
            body.trim_end()
        );
        self.write_file(&path, file)
            .map_err(|e| Error::Memory(format!("knowledge replace: {}: {e}", rel_path)))?;
        Ok(1)
    }

    /// One stripping step for [`Self::strip_self_headings`]: the paragraph
    /// with one leading amendment heading removed (every line kept), or
    /// `None` when it does not open with a stamp-shaped heading.
    fn leading_self_heading(paragraph: &str) -> Option<&str> {
        let line = paragraph.lines().next()?;
        let bytes = line.as_bytes();
        let word_len = if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"amended") {
            7
        } else if bytes.len() >= 9 && bytes[..9].eq_ignore_ascii_case(b"amendment") {
            9
        } else {
            return None;
        };
        // Word boundary — "amendedness"/"amendmental" are not the stamp word.
        match line[word_len..].chars().next() {
            Some(' ' | '\t' | '(' | ':') => {}
            _ => return None,
        }
        // The head ends at the heading's colon — but a colon INSIDE a
        // parenthesized attribution group ("(review L1: the message was
        // wrong)") does not close it, and a heading may carry no colon at all
        // (the text follows on the next line). So try every colon on the line,
        // then the whole line itself, and strip at the first candidate whose
        // head reads as a stamp. Since the line starts at offset 0, an index
        // into it is also an index into the paragraph.
        let candidates = line
            .match_indices(':')
            .map(|(i, _)| i)
            .filter(|i| *i >= word_len)
            .chain(std::iter::once(line.len()));
        for colon in candidates {
            let head = line[word_len..colon].trim();
            if head.is_empty() || head.chars().count() > 120 || !Self::stamp_shaped(head) {
                continue;
            }
            let remainder = if colon == line.len() {
                // The whole line was the heading: the remainder starts on the
                // next line, past its newline.
                let rest = &paragraph[line.len()..];
                rest.strip_prefix('\n').unwrap_or(rest)
            } else {
                &paragraph[colon + 1..]
            };
            return Some(remainder);
        }
        None
    }

    /// Whether `head` — the text between the `amended`/`amendment` word and the
    /// heading's colon — reads as a self-supplied stamp rather than prose.
    /// Stamp shapes: a parenthesized attribution group ("(plan 987fef4c)"), or
    /// a leading four-digit year with a date-shaped tail ("2027-01-14",
    /// "2027-01-14 (plan 987fef4c, backlog 56168c38)").
    fn stamp_shaped(head: &str) -> bool {
        if head.starts_with('(') {
            return head.ends_with(')');
        }
        if head.len() < 4 || !head.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
            return false;
        }
        // Anything between the year and a closing attribution group may only be
        // the rest of the date (the group's own content is free-form).
        let date_char =
            |b: u8| b.is_ascii_digit() || matches!(b, b'-' | b'/' | b'.' | b':' | b',' | b' ');
        let tail = head[4..].trim();
        match tail.find('(') {
            Some(open) => tail[open..].ends_with(')') && tail[..open].bytes().all(date_char),
            None => tail.bytes().all(date_char),
        }
    }

    /// Strip a leading self-supplied amendment heading from `paragraph` and
    /// return the text plus the number of headings removed (backlog 488248ce).
    ///
    /// [`Self::amend`] prefixes its own dated `Amended <date>: ` heading, so a
    /// caller-supplied one would double it — and its date could contradict the
    /// stamp the tool wrote. A heading is recognized only on the FIRST LINE,
    /// and only in stamp shapes: `amended`/`amendment` (any case, at a word
    /// boundary) followed by a head of at most 120 chars that is either a
    /// parenthesized group (`Amendment (plan 987fef4c): …`) or a leading
    /// four-digit year with a date-shaped tail (`2027-01-14: …`,
    /// `2027-01-14 (plan 987fef4c, backlog 56168c38): …`). The head ends at
    /// the first colon yielding such a shape — a colon inside the group
    /// (`(review L1: the message was wrong)`) cannot end it — and a first line
    /// that is all heading with no colon at all is stripped likewise, its text
    /// taken from the following line. Stripping repeats until the text no
    /// longer opens with a heading, so `Amended A: Amended B: text` collapses
    /// to `text`; every other line is preserved. Prose that merely opens with
    /// the word is returned verbatim, and a heading with no text after it
    /// strips to the empty string — the caller's emptiness check reports that
    /// as nothing to amend.
    pub fn strip_self_headings(paragraph: &str) -> (String, usize) {
        let mut rest = paragraph.trim();
        let mut stripped = 0;
        while let Some(remainder) = Self::leading_self_heading(rest) {
            rest = remainder.trim_start();
            stripped += 1;
        }
        (rest.to_string(), stripped)
    }

    /// Append a dated amendment paragraph to a record's body (plan be16ea36
    /// step 7): the sanctioned way to ADD information to a knowledge record
    /// without replacing it — `memory_amend`'s backing. Append-only: the
    /// existing body is preserved verbatim, so the row-digest guard can
    /// never fire (the body only grows). Refuses unknown rel paths (not a
    /// knowledge record) and superseded records (history is never edited —
    /// amend the successor instead). Returns the rel path (unchanged).
    pub fn amend(&self, rel_path: &str, paragraph: &str) -> Result<String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| Error::Memory("knowledge lock poisoned".into()))?;
        let path = self.knowledge_dir.join(rel_path);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| Error::Memory(format!("knowledge amend: {}: {e}", rel_path)))?;
        let record = parse_file(rel_path, &text).ok_or_else(|| {
            Error::Memory(format!(
                "knowledge amend: {}: not a knowledge record",
                rel_path
            ))
        })?;
        if record.status == KnowledgeStatus::Superseded {
            return Err(Error::Memory(format!(
                "refused: {rel_path} is superseded (history is never edited) — \
                 amend its successor instead"
            )));
        }
        let paragraph = paragraph.trim();
        if paragraph.is_empty() {
            return Err(Error::Memory(
                "nothing to amend: the paragraph is empty".into(),
            ));
        }
        // A caller-supplied amendment heading is stripped (backlog 488248ce):
        // the stamp below is then the only heading, and its date is
        // authoritative — a caller's own date can never contradict the line
        // it heads.
        let (paragraph, _) = Self::strip_self_headings(paragraph);
        if paragraph.is_empty() {
            return Err(Error::Memory(
                "nothing to amend: the paragraph is only an 'Amended …' heading — pass the \
                 amendment text itself (the tool stamps the heading)"
                    .into(),
            ));
        }
        let body = format!(
            "{}\n\nAmended {}: {}",
            record.body.trim_end(),
            self.stamped_date(),
            paragraph
        );
        let file = format!(
            "{}\n{}\n",
            render_front_matter(
                &record.title,
                record.status,
                record.supersedes.as_deref(),
                record.created.as_deref(),
                record.evidence.as_deref(),
                &record.sources,
                record.commit.as_deref()
            ),
            body
        );
        self.write_file(&path, file)?;
        Ok(rel_path.to_string())
    }

    /// True when `candidate` carries the row-digest signature: strictly
    /// shorter than the file's current body AND its last non-empty line is
    /// a knowledge-path pointer (contains `.coding/knowledge/`, ends with
    /// `.md`). Such content is a condensed pointer AT the file — writing
    /// it over the body destroys the detail it points at. False positives
    /// are safe (a refusal, never data loss); legitimate updates — full
    /// bodies, or short ones without a pointer tail — pass through.
    fn looks_like_row_digest(candidate: &str, current_body: &str) -> bool {
        if candidate.trim().len() >= current_body.trim().len() {
            return false;
        }
        let Some(last) = candidate.lines().rev().find(|l| !l.trim().is_empty()) else {
            return false;
        };
        let last = last.trim();
        last.contains(".coding/knowledge/") && last.ends_with(".md")
    }

    /// Supersede a record: write the successor file (same type dir, new
    /// date-slug, front matter `supersedes = "<old slug>"`) and flip the old
    /// file's status to `superseded`. Supersede-not-delete: the old file
    /// stays on disk as history. Returns the successor's rel path.
    pub fn supersede(&self, old_rel: &str, new_title: &str, new_body: &str) -> Result<String> {
        self.supersede_with_evidence(old_rel, new_title, new_body, None)
    }

    /// [`Self::supersede`] with the successor's evidence. A successor does
    /// NOT inherit the old record's evidence — it is a new claim and must
    /// state how it is known itself (plan 373dec00 step 4). The old file's
    /// flip preserves the OLD record's own evidence.
    pub fn supersede_with_evidence(
        &self,
        old_rel: &str,
        new_title: &str,
        new_body: &str,
        evidence: Option<&str>,
    ) -> Result<String> {
        self.supersede_with_sources(old_rel, new_title, new_body, evidence, &[])
    }

    /// [`Self::supersede_with_evidence`] with the SUCCESSOR's sources (plan
    /// 466cf90e): a successor is a NEW claim written now, so it carries the
    /// sources it was given and a fresh `commit` stamp — never the old
    /// record's. The old file keeps its own sources and commit when it flips.
    pub fn supersede_with_sources(
        &self,
        old_rel: &str,
        new_title: &str,
        new_body: &str,
        evidence: Option<&str>,
        sources: &[String],
    ) -> Result<String> {
        let evidence = evidence.map(str::trim).filter(|e| !e.is_empty());
        let sources = validate_sources(sources).map_err(Error::Memory)?;
        let commit = self.head_commit();
        let _guard = self
            .lock
            .lock()
            .map_err(|_| Error::Memory("knowledge lock poisoned".into()))?;
        // Read the old record to learn its slug (the successor's supersedes).
        let old_path = self.knowledge_dir.join(old_rel);
        let old_text = std::fs::read_to_string(&old_path)
            .map_err(|e| Error::Memory(format!("knowledge supersede: {}: {e}", old_rel)))?;
        let old = parse_file(old_rel, &old_text).ok_or_else(|| {
            Error::Memory(format!(
                "knowledge supersede: {}: not a knowledge record",
                old_rel
            ))
        })?;
        let dir = dir_for_record_type(old.record_type).ok_or_else(|| {
            Error::Memory(format!(
                "record type '{}' has no knowledge home",
                old.record_type
            ))
        })?;
        // The successor's front-matter title is BARE (no typed prefix) — the
        // record's own type is authoritative (see `bare_title`).
        let new_title = Self::bare_title(new_title, old.record_type);
        let date = self.stamped_date();
        let base = slug_for(&new_title, &date);
        let new_rel = self.new_file_rel(dir, &base);
        // Successor file.
        let successor_path = self.knowledge_dir.join(&new_rel);
        std::fs::create_dir_all(successor_path.parent().unwrap())?;
        let file = format!(
            "{}\n{}\n",
            render_front_matter(
                &new_title,
                KnowledgeStatus::Live,
                Some(&old.slug),
                Some(&date),
                evidence,
                &sources,
                commit.as_deref()
            ),
            new_body
        );
        self.write_file(&successor_path, file)?;
        // Flip the old file (preserve its title/created; mark superseded).
        let flipped = format!(
            "{}\n{}\n",
            render_front_matter(
                &old.title,
                KnowledgeStatus::Superseded,
                old.supersedes.as_deref(),
                old.created.as_deref(),
                old.evidence.as_deref(),
                &old.sources,
                old.commit.as_deref()
            ),
            old.body
        );
        self.write_file(&old_path, flipped)?;
        Ok(new_rel)
    }

    /// Hard-delete a record's file (junk cleanup — the truth itself dies).
    pub fn delete(&self, rel_path: &str) -> Result<String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| Error::Memory("knowledge lock poisoned".into()))?;
        let path = self.knowledge_dir.join(rel_path);
        std::fs::remove_file(&path)
            .map_err(|e| Error::Memory(format!("knowledge delete: {}: {e}", rel_path)))?;
        Ok(rel_path.to_string())
    }

    /// The rel path of a record by type+slug — `Some` when the file exists
    /// (the deterministic file a successor's `supersedes` references).
    pub fn resolve(&self, record_type: MemoryRecordType, slug: &str) -> Option<String> {
        let dir = dir_for_record_type(record_type)?;
        let rel = format!("{dir}/{slug}.md");
        self.knowledge_dir.join(&rel).is_file().then_some(rel)
    }
}

/// Format epoch seconds as a UTC calendar date (`YYYY-MM-DD`) — Howard
/// Hinnant's `civil_from_days`, exact for the full day range (the crate has
/// no chrono dependency; mirrors the memory tools' `format_epoch_date`).
fn fmt_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "+++\ntitle = \"Typed records as files\"\nstatus = \"superseded\"\nsupersedes = \"2026-08-23-merge-bundles\"\ncreated = \"2026-08-23\"\n+++\n\nAdopted files as truth. See [[decision/2026-08-23-merge-bundles]],\n[[plan/d16b3c22-afa1-4ff3-afc1-83872e9b02c6]], [[review/2026-08-20-git-tab-dag-review]],\n[[spec/branch-strategy]] and [[src/memory/knowledge.rs]]. Plain [[word]] too.\n";

    #[test]
    fn parses_front_matter_links_and_status() {
        let rec = parse_file("decision/2026-08-23-typed-records-as-files.md", FULL)
            .expect("knowledge shape parses");
        assert_eq!(rec.record_type, MemoryRecordType::Decision);
        assert_eq!(rec.slug, "2026-08-23-typed-records-as-files");
        assert_eq!(rec.title, "Typed records as files");
        assert_eq!(rec.status, KnowledgeStatus::Superseded);
        assert_eq!(rec.supersedes.as_deref(), Some("2026-08-23-merge-bundles"));
        assert_eq!(rec.created.as_deref(), Some("2026-08-23"));
        assert_eq!(
            rec.source_key(),
            "knowledge:decision/2026-08-23-typed-records-as-files"
        );
        assert_eq!(rec.typed_title(), "DECISION: Typed records as files");
        assert_eq!(
            rec.pointer_line(),
            "path .coding/knowledge/decision/2026-08-23-typed-records-as-files.md"
        );

        let kinds: Vec<_> = rec
            .links
            .iter()
            .map(|l| (l.target.as_str(), l.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (
                    "decision/2026-08-23-merge-bundles",
                    KnowledgeLinkKind::Knowledge
                ),
                (
                    "plan/d16b3c22-afa1-4ff3-afc1-83872e9b02c6",
                    KnowledgeLinkKind::Plan
                ),
                (
                    "review/2026-08-20-git-tab-dag-review",
                    KnowledgeLinkKind::Review
                ),
                ("spec/branch-strategy", KnowledgeLinkKind::Knowledge),
                ("src/memory/knowledge.rs", KnowledgeLinkKind::File),
                ("word", KnowledgeLinkKind::Other),
            ]
        );
    }

    #[test]
    fn degrades_without_front_matter() {
        let text = "# Branch strategy\n\nWorking branches merge into develop.\n";
        let rec = parse_file("spec/2026-08-23-branch-strategy.md", text).unwrap();
        assert_eq!(rec.title, "Branch strategy");
        assert_eq!(rec.status, KnowledgeStatus::Live);
        assert_eq!(rec.supersedes, None);
        // No front-matter created → the slug's date prefix is the fallback.
        assert_eq!(rec.created.as_deref(), Some("2026-08-23"));
        assert!(rec.body.contains("Working branches"));
    }

    #[test]
    fn parse_file_accepts_a_leading_byte_order_mark() {
        // A mark in front of the front-matter fence must not make it
        // unrecognized: the record keeps its title and type either way.
        let plain = parse_file("decision/2026-08-23-typed-records-as-files.md", FULL).unwrap();
        let marked_text = format!("\u{feff}{FULL}");
        let marked = parse_file(
            "decision/2026-08-23-typed-records-as-files.md",
            &marked_text,
        )
        .expect("a leading BOM must not break the front-matter parse");
        assert_eq!(marked.title, plain.title);
        assert_eq!(marked.title, "Typed records as files");
        assert_eq!(marked.record_type, plain.record_type);
        assert_eq!(marked.status, plain.status);
        assert_eq!(marked.supersedes, plain.supersedes);
    }

    #[test]
    fn degrades_on_bad_toml_and_unclosed_fence() {
        // A fence with invalid TOML: the parse still succeeds with defaults
        // and the body after the closing fence is kept.
        let bad = "+++\ntitle = missing-quotes\n+++\n\nBody survives.\n";
        let rec = parse_file("how/release-checklist.md", bad).unwrap();
        assert_eq!(rec.status, KnowledgeStatus::Live);
        assert!(rec.body.contains("Body survives."));
        // Title degraded from body (no heading → first content line).
        assert_eq!(rec.title, "Body survives.");

        // An unclosed fence is all body.
        let unclosed = "+++\ntitle = \"x\"\n\nNo closing fence.\n";
        let rec = parse_file("how/unclosed.md", unclosed).unwrap();
        assert!(rec.body.contains("No closing fence."));
    }

    #[test]
    fn empty_front_matter_fields_fall_back() {
        let text = "+++\ntitle = \"\"\nstatus = \"bogus\"\n+++\n\n# Heading title\n";
        let rec = parse_file("bug/2026-08-19-os-error-5.md", text).unwrap();
        assert_eq!(rec.title, "Heading title");
        assert_eq!(rec.status, KnowledgeStatus::Live);
        assert_eq!(rec.created.as_deref(), Some("2026-08-19"));
    }

    #[test]
    fn unknown_paths_return_none() {
        assert!(parse_file("notes/foo.md", "body").is_none());
        assert!(parse_file("plan/foo.md", "body").is_none());
        assert!(parse_file("review/foo.md", "body").is_none());
        assert!(parse_file("decision/foo.txt", "body").is_none());
        assert!(parse_file("foo.md", "body").is_none());
    }

    #[test]
    fn dir_type_roundtrip() {
        for dir in ["spec", "decision", "bug", "how"] {
            let t = record_type_for_dir(dir).unwrap();
            assert_eq!(dir_for_record_type(t), Some(dir));
        }
        assert!(record_type_for_dir("plan").is_none());
        assert!(record_type_for_dir("review").is_none());
        assert!(record_type_for_dir("notes").is_none());
        assert!(dir_for_record_type(MemoryRecordType::Plan).is_none());
        assert!(dir_for_record_type(MemoryRecordType::None).is_none());
        assert_eq!(title_prefix(MemoryRecordType::Spec), Some("SPEC:"));
        assert_eq!(title_prefix(MemoryRecordType::How), Some("HOW:"));
        assert_eq!(title_prefix(MemoryRecordType::Plan), None);
    }

    #[test]
    fn slug_generation() {
        assert_eq!(
            slug_for("Typed records as files!", "2026-08-23"),
            "2026-08-23-typed-records-as-files"
        );
        assert_eq!(
            slug_for("  OS error 5 -- misdirection  ", "2026-08-19"),
            "2026-08-19-os-error-5-misdirection"
        );
        // Long titles cap at the title-part limit, char-safe, no trailing
        // hyphen from the cut.
        let long = "w".repeat(200);
        assert_eq!(
            slug_for(&long, "2026-08-23"),
            format!("2026-08-23-{}", "w".repeat(SLUG_TITLE_MAX_CHARS))
        );
        let mixed = "ab\u{e9}cd -- ef"; // non-ASCII acts as a separator
        assert_eq!(slug_for(mixed, "2026-08-23"), "2026-08-23-ab-cd-ef");
        // No ASCII letters at all → the `record` fallback.
        assert_eq!(
            slug_for("\u{e9}\u{e8}\u{ea}", "2026-08-23"),
            "2026-08-23-record"
        );
    }

    #[test]
    fn date_from_slug_shape() {
        assert_eq!(date_from_slug("2026-08-23-foo"), Some("2026-08-23"));
        assert_eq!(date_from_slug("2026-08-23"), None); // bare date, no slug part
        assert_eq!(date_from_slug("release-checklist"), None);
        assert_eq!(date_from_slug("2026-8-23-foo"), None);
    }

    #[test]
    fn link_extraction_edges() {
        let links = extract_links("a [[one]] b [[]] c [[two ]] [[plan/x]]");
        let targets: Vec<_> = links.iter().map(|l| l.target.as_str()).collect();
        assert_eq!(targets, vec!["one", "two", "plan/x"]);
        // Unclosed bracket ends the scan; nested brackets degrade gracefully.
        assert!(extract_links("[[unclosed").is_empty());
        assert_eq!(extract_links("[[[x]]]")[0].target, "[x");
        assert!(extract_links("plain text").is_empty());
    }

    // ── KnowledgeStore (file-backed writer) ──────────────────────────────

    const CLOCK: i64 = 1_769_904_000; // 2026-02-01 UTC

    fn make_store() -> (tempfile::TempDir, KnowledgeStore) {
        let dir = tempfile::tempdir().unwrap();
        let ks = KnowledgeStore::with_clock(dir.path().join(".coding/knowledge"), || CLOCK);
        (dir, ks)
    }

    fn read_file(rel: &str, dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join(rel)).unwrap()
    }

    #[test]
    fn machine_write_file_replaces_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let store = KnowledgeStore::with_clock_machine(dir.path(), || 0);
        let path = dir.path().join("x.md");
        store.write_file(&path, "first".to_string()).unwrap();
        store.write_file(&path, "second".to_string()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temps: {leftovers:?}");
    }

    #[test]
    fn write_creates_live_file_with_front_matter() {
        let (dir, ks) = make_store();
        let rel = ks
            .write(
                MemoryRecordType::Decision,
                "Typed records as files",
                "Body text.\nSecond line.",
            )
            .unwrap();
        assert_eq!(rel, "decision/2026-02-01-typed-records-as-files.md");
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        assert!(
            text.starts_with(
                "+++\ntitle = \"Typed records as files\"\ncreated = \"2026-02-01\"\n+++\n"
            ),
            "{text}"
        );
        assert!(text.contains("Body text.\nSecond line.\n"));
        // Round-trips through the parser as a live record.
        let rec = parse_file(&rel, &text).unwrap();
        assert_eq!(rec.record_type, MemoryRecordType::Decision);
        assert_eq!(rec.status, KnowledgeStatus::Live);
        assert_eq!(rec.supersedes, None);
    }

    #[test]
    fn write_rejects_non_knowledge_types() {
        let (_dir, ks) = make_store();
        for t in [
            MemoryRecordType::Plan,
            MemoryRecordType::Review,
            MemoryRecordType::None,
        ] {
            assert!(ks.write(t, "x", "y").is_err());
        }
    }

    #[test]
    fn write_collisions_get_a_suffix() {
        let (_dir, ks) = make_store();
        let a = ks
            .write(MemoryRecordType::How, "run tests", "body")
            .unwrap();
        let b = ks
            .write(MemoryRecordType::How, "run tests", "body2")
            .unwrap();
        assert_eq!(a, "how/2026-02-01-run-tests.md");
        assert_eq!(b, "how/2026-02-01-run-tests-2.md");
    }

    #[test]
    fn write_uses_the_wall_clock_even_when_a_future_dated_file_exists() {
        // Plan ecf59f53: a session with its clock set to January 2027
        // wrote 336 knowledge files dated 2027-01-11, and the artifact
        // floor then copied that future date onto EVERY later record. New
        // records take the wall clock — a future-dated file on disk moves
        // nothing.
        let dir = tempfile::tempdir().unwrap();
        let spec = dir.path().join(".coding/knowledge/spec");
        std::fs::create_dir_all(&spec).unwrap();
        std::fs::write(spec.join("2027-01-11-old.md"), "future-dated body").unwrap();
        // 1_793_491_200 = 2026-11-01 UTC — the real date, behind the file.
        let ks = KnowledgeStore::with_clock(dir.path().join(".coding/knowledge"), || 1_793_491_200);
        let rel = ks
            .write(MemoryRecordType::Decision, "Today record", "body")
            .unwrap();
        assert_eq!(rel, "decision/2026-11-01-today-record.md");
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        assert!(
            text.starts_with("+++\ntitle = \"Today record\"\ncreated = \"2026-11-01\"\n+++\n"),
            "created must take the wall clock, not the on-disk future date: {text}"
        );
        // Acceptance scenario: existing (misdated) files keep their names
        // and bytes — history is never rewritten.
        assert_eq!(
            std::fs::read_to_string(spec.join("2027-01-11-old.md")).unwrap(),
            "future-dated body"
        );
    }

    #[test]
    fn supersede_successor_carries_the_wall_clock_not_the_disk_date() {
        // The supersede successor stamps through the same wall-clock rule:
        // a future-dated file on disk (a clock-ahead session — the
        // 2027-01-11 incident, plan ecf59f53) must not move the
        // successor's date.
        let dir = tempfile::tempdir().unwrap();
        let spec = dir.path().join(".coding/knowledge/spec");
        std::fs::create_dir_all(&spec).unwrap();
        std::fs::write(spec.join("2027-01-11-old.md"), "future-dated body").unwrap();
        // 1_793_491_200 = 2026-11-01 UTC — the real date, behind the file.
        let ks = KnowledgeStore::with_clock(dir.path().join(".coding/knowledge"), || 1_793_491_200);
        let old = ks
            .write(MemoryRecordType::How, "Old record", "old body")
            .unwrap();
        assert_eq!(old, "how/2026-11-01-old-record.md");
        let successor = ks.supersede(&old, "New record", "new body").unwrap();
        assert_eq!(successor, "how/2026-11-01-new-record.md");
        let text = read_file(&format!(".coding/knowledge/{successor}"), &dir);
        assert!(
            text.contains("supersedes = \"2026-11-01-old-record\""),
            "the successor must supersede the old slug: {text}"
        );
        assert!(
            text.contains("created = \"2026-11-01\""),
            "created must take the wall clock, not the on-disk future date: {text}"
        );
    }

    #[test]
    fn update_preserves_identity_and_status() {
        let (dir, ks) = make_store();
        let rel = ks
            .write(MemoryRecordType::Bug, "os error 5", "old body")
            .unwrap();
        ks.update(
            &rel,
            Some("OS error 5 misdirection"),
            Some("new body"),
            None,
        )
            .unwrap();
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        let rec = parse_file(&rel, &text).unwrap();
        assert_eq!(rec.title, "OS error 5 misdirection");
        assert_eq!(rec.body, "new body");
        assert_eq!(rec.status, KnowledgeStatus::Live);
    }

    #[test]
    fn evidence_round_trips_through_the_knowledge_file() {
        let (dir, ks) = make_store();
        let rel = ks
            .write_with_evidence(
                MemoryRecordType::Spec,
                "Evidence ride-along",
                "Body text.",
                Some("  tests/memory.rs::evidence_round_trips  "),
            )
            .unwrap();
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        // The field sits after `created`, escaped like every other string.
        assert!(
            text.starts_with(
                "+++\ntitle = \"Evidence ride-along\"\ncreated = \"2026-02-01\"\n\
                 evidence = \"tests/memory.rs::evidence_round_trips\"\n+++\n"
            ),
            "{text}"
        );
        let rec = parse_file(&rel, &text).unwrap();
        assert_eq!(
            rec.evidence.as_deref(),
            Some("tests/memory.rs::evidence_round_trips")
        );
        // A blank evidence string is no evidence at all.
        let blank = ks
            .write_with_evidence(MemoryRecordType::Spec, "Blank evidence", "b", Some("   "))
            .unwrap();
        let rec = parse_file(&blank, &read_file(&format!(".coding/knowledge/{blank}"), &dir))
            .unwrap();
        assert_eq!(rec.evidence, None);
    }

    #[test]
    fn old_knowledge_files_parse_unchanged() {
        let (dir, ks) = make_store();
        // A file written before the field existed: front matter with no
        // `evidence` key parses to None and the record keeps every other
        // field and its exact body.
        let spec = dir.path().join(".coding/knowledge/spec");
        std::fs::create_dir_all(&spec).unwrap();
        let text = "+++\ntitle = \"Old record\"\ncreated = \"2026-01-02\"\n\
                    supersedes = \"2026-01-01-prior\"\n+++\nold body\n";
        std::fs::write(spec.join("2026-01-02-old-record.md"), text).unwrap();
        let rel = "spec/2026-01-02-old-record.md";
        let rec = parse_file(rel, text).unwrap();
        assert_eq!(rec.evidence, None);
        assert_eq!(rec.title, "Old record");
        assert_eq!(rec.created.as_deref(), Some("2026-01-02"));
        assert_eq!(rec.supersedes.as_deref(), Some("2026-01-01-prior"));
        assert_eq!(rec.body, "old body");
        // The store still reads it, and an unaffected rewrite leaves the file
        // byte-identical (no evidence key invented).
        assert_eq!(
            ks.resolve(MemoryRecordType::Spec, "2026-01-02-old-record"),
            Some(rel.to_string())
        );
        assert_eq!(read_file(&format!(".coding/knowledge/{rel}"), &dir), text);
    }

    #[test]
    fn evidence_survives_update_amend_and_replace() {
        let (dir, ks) = make_store();
        let rel = ks
            .write_with_evidence(
                MemoryRecordType::How,
                "Rebuild the index",
                "Run the rebuild.",
                Some("settings, Memory, Rebuild"),
            )
            .unwrap();
        let evidence = || -> Option<String> {
            let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
            parse_file(&rel, &text).unwrap().evidence
        };
        // update() with no new evidence keeps the record's.
        ks.update(&rel, Some("Rebuild the index from files"), None, None)
            .unwrap();
        assert_eq!(evidence().as_deref(), Some("settings, Memory, Rebuild"));
        // amend() keeps it.
        ks.amend(&rel, "Amended: the button also rebuilds the graph.").unwrap();
        assert_eq!(evidence().as_deref(), Some("settings, Memory, Rebuild"));
        // replace_in_body() keeps it.
        ks.replace_in_body(&rel, "rebuilds the graph", "reindexes the graph").unwrap();
        assert_eq!(evidence().as_deref(), Some("settings, Memory, Rebuild"));
        // A later update CAN replace it.
        ks.update(&rel, None, None, Some("verified 2026-02-02")).unwrap();
        assert_eq!(evidence().as_deref(), Some("verified 2026-02-02"));
    }

    #[test]
    fn a_successor_does_not_inherit_evidence() {
        let (dir, ks) = make_store();
        let old = ks
            .write_with_evidence(
                MemoryRecordType::Decision,
                "Old storage",
                "old body",
                Some("the 2026-01-05 benchmark"),
            )
            .unwrap();
        let successor = ks.supersede(&old, "New storage", "new body").unwrap();
        let succ_text = read_file(&format!(".coding/knowledge/{successor}"), &dir);
        assert_eq!(parse_file(&successor, &succ_text).unwrap().evidence, None);
        // The old file keeps ITS evidence through the superseded flip.
        let old_text = read_file(&format!(".coding/knowledge/{old}"), &dir);
        let old_rec = parse_file(&old, &old_text).unwrap();
        assert_eq!(old_rec.status, KnowledgeStatus::Superseded);
        assert_eq!(old_rec.evidence.as_deref(), Some("the 2026-01-05 benchmark"));
        // A successor that states its own evidence carries just that.
        let second = ks
            .supersede_with_evidence(&old, "Newer storage", "newer body", Some("the 2026-02-02 run"))
            .unwrap();
        let text = read_file(&format!(".coding/knowledge/{second}"), &dir);
        assert_eq!(
            parse_file(&second, &text).unwrap().evidence.as_deref(),
            Some("the 2026-02-02 run")
        );
    }

    #[test]
    fn write_at_keeps_existing_evidence() {
        let (dir, ks) = make_store();
        let rel = ks
            .write_at(MemoryRecordType::Bug, "plan-1", "Plan 1 outcome", "first body")
            .unwrap();
        ks.update(&rel, None, None, Some("tests/plan_close.rs::bug_capture"))
            .unwrap();
        // A re-finish rewrites the same slug: the evidence must survive it.
        let again = ks
            .write_at(
                MemoryRecordType::Bug,
                "plan-1",
                "Plan 1 outcome",
                "second body",
            )
            .unwrap();
        assert_eq!(again, rel);
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        let rec = parse_file(&rel, &text).unwrap();
        assert_eq!(rec.body, "second body");
        assert_eq!(
            rec.evidence.as_deref(),
            Some("tests/plan_close.rs::bug_capture")
        );
    }

    #[test]
    fn amend_appends_dated_paragraph_and_preserves_body() {
        let (dir, ks) = make_store();
        let rel = ks
            .write(
                MemoryRecordType::Decision,
                "storage engine",
                "the store is sqlite",
            )
            .unwrap();
        // Append-only: a SHORT paragraph into a LONGER body succeeds — the
        // row-digest guard can never fire because the body only grows.
        ks.amend(&rel, "with WAL mode").unwrap();
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        let rec = parse_file(&rel, &text).unwrap();
        assert_eq!(rec.status, KnowledgeStatus::Live);
        assert_eq!(rec.title, "storage engine");
        assert!(
            rec.body
                .starts_with("the store is sqlite\n\nAmended 2026-02-01: with WAL mode"),
            "{}",
            rec.body
        );

        // Unknown rel path refused.
        assert!(ks.amend("decision/does-not-exist.md", "x").is_err());
        // Empty paragraph refused.
        assert!(ks.amend(&rel, "   ").is_err());

        // Superseded records are refused — history is never edited; the
        // successor itself is amendable.
        let succ = ks.supersede(&rel, "storage engine v2", "new body").unwrap();
        assert!(ks.amend(&rel, "x").is_err());
        ks.amend(&succ, "amend the successor").unwrap();
    }

    #[test]
    fn amend_strips_self_supplied_heading_and_stamps_its_own_date() {
        // Regression (backlog 488248ce / reviewer finding LOW 1 in
        // .coding/reviews/2026-09-15-imperative-steering-phrasing-review.md):
        // amend prefixes its own "Amended <date>: " stamp, so a paragraph that
        // already opens with a heading produced "Amended 2027-01-11: Amended
        // 2027-01-14: …" — a doubled heading whose dates disagree. The
        // supplied heading is stripped and the tool's stamp stays
        // authoritative: exactly ONE heading ever lands.
        let (dir, ks) = make_store();
        // Every stamped heading — "Amended" or "Amendment", any case.
        let headings = |body: &str| {
            let lower = body.to_lowercase();
            lower.matches("amended").count() + lower.matches("amendment").count()
        };
        let amended = |paragraph: &str| {
            let rel = ks
                .write(
                    MemoryRecordType::Decision,
                    "storage engine",
                    "the store is sqlite",
                )
                .unwrap();
            ks.amend(&rel, paragraph).unwrap();
            let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
            parse_file(&rel, &text).unwrap().body
        };

        // The reported shape: a date-headed paragraph.
        let body = amended("Amended 2027-01-14: the zero-file hint's wording changed");
        assert_eq!(headings(&body), 1, "{body}");
        assert!(
            body.contains("Amended 2026-02-01: the zero-file hint's wording changed"),
            "{body}"
        );

        // The parenthetical variant that hit the second record.
        let body = amended(
            "Amended 2027-01-14 (plan 987fef4c, backlog 56168c38 — notes): \
             the nudge tails are imperatives",
        );
        assert_eq!(headings(&body), 1, "{body}");
        assert!(
            body.contains("Amended 2026-02-01: the nudge tails are imperatives"),
            "{body}"
        );

        // Uppercase + review-attributed variant (a shape already on disk).
        let body = amended("AMENDED 2027-01-11 (review L1, plan 9441d776): x");
        assert_eq!(headings(&body), 1, "{body}");
        assert!(body.contains("Amended 2026-02-01: x"), "{body}");

        // "Amendment (…)" — the other named form.
        let body = amended("Amendment (plan 987fef4c): y");
        assert_eq!(headings(&body), 1, "{body}");
        assert!(body.contains("Amended 2026-02-01: y"), "{body}");

        // A colon inside the attribution group does not fool the strip (review
        // LOW 1).
        let body = amended(
            "Amended 2027-01-14 (review L1: the message was wrong): the wording changed",
        );
        assert_eq!(headings(&body), 1, "{body}");
        assert!(
            body.contains("Amended 2026-02-01: the wording changed"),
            "{body}"
        );

        // A doubled chain collapses to one heading in a single amend.
        let body = amended("Amended 2027-01-11: Amended 2027-01-14: z");
        assert_eq!(headings(&body), 1, "{body}");
        assert!(body.contains("Amended 2026-02-01: z"), "{body}");

        // Prose that merely OPENS with the word is not a heading — it must
        // survive verbatim (no content swallowed by a greedy strip).
        let prose = "Amended the readme and the changelog: both now mention the flag";
        let body = amended(prose);
        assert!(body.contains(prose), "prose must survive verbatim: {body}");
        let prose = "Landed outcome (2027-01-14): the clamp is in place";
        let body = amended(prose);
        assert!(body.contains(prose), "prose must survive verbatim: {body}");

        // A bare heading is not a paragraph — nothing left to amend.
        let rel = ks
            .write(MemoryRecordType::Decision, "bare heading", "body")
            .unwrap();
        assert!(ks.amend(&rel, "Amended 2027-01-14:").is_err());
    }

    #[test]
    fn strip_self_headings_matches_stamp_shapes_only() {
        let strip = KnowledgeStore::strip_self_headings;
        assert_eq!(strip("Amended 2027-01-14: x"), ("x".to_string(), 1));
        assert_eq!(
            strip("Amended 2027-01-14 (plan 987fef4c, backlog 56168c38 — notes): x"),
            ("x".to_string(), 1)
        );
        assert_eq!(
            strip("AMENDED 2027-01-11 (review L1, plan 9441d776): x"),
            ("x".to_string(), 1)
        );
        assert_eq!(strip("Amendment (plan 987fef4c): y"), ("y".to_string(), 1));
        assert_eq!(strip("amended 2026-02-01: y"), ("y".to_string(), 1));
        // A doubled chain collapses in one call.
        assert_eq!(
            strip("Amended 2027-01-11: Amended 2027-01-14: z"),
            ("z".to_string(), 2)
        );
        // Lines after the heading survive; a bare heading strips to nothing.
        assert_eq!(
            strip("Amended 2027-01-14: first\n\nsecond"),
            ("first\n\nsecond".to_string(), 1)
        );
        assert_eq!(
            strip("Amended 2027-01-14:\nSecond line."),
            ("Second line.".to_string(), 1)
        );
        assert_eq!(strip("Amended 2027-01-14:"), (String::new(), 1));
        // An over-long head is prose, not a stamp.
        let wide = format!("Amended 2027-01-14 ({}): x", "notes,".repeat(24));
        assert_eq!(strip(&wide), (wide.clone(), 0));
        // A colon INSIDE the attribution group does not end the head (review
        // LOW 1): the strip still fires, and the group is never emitted as the
        // paragraph's text.
        assert_eq!(
            strip("Amended 2027-01-14 (review L1: the message was wrong): the wording changed"),
            ("the wording changed".to_string(), 1)
        );
        assert_eq!(
            strip("Amendment (plan 987fef4c: the nudge fix): x"),
            ("x".to_string(), 1)
        );
        // A heading line with no colon at all: the whole first line is the
        // heading and the text follows on the next line.
        assert_eq!(
            strip("Amended 2027-01-14\n\nBody text"),
            ("Body text".to_string(), 1)
        );
        assert_eq!(
            strip("Amended 2027-01-14\nBody text"),
            ("Body text".to_string(), 1)
        );
        assert_eq!(
            strip("Amendment (plan 987fef4c)\nBody text"),
            ("Body text".to_string(), 1)
        );
        assert_eq!(strip("Amended 2027-01-14"), (String::new(), 1));
        // Not headings: prose that merely opens with the word, a longer word,
        // a year inside a sentence, an unrelated parenthetical, or a prose line
        // with interior colons — all must survive verbatim.
        for prose in [
            "Amended the readme and the changelog: both now mention the flag",
            "Landed outcome (2027-01-14): the clamp is in place",
            "Amendedness: not a stamp",
            "Amended 2027 was the year the store moved: really",
        ] {
            assert_eq!(strip(prose), (prose.to_string(), 0), "{prose}");
        }
    }

    #[test]
    fn replace_unique_requires_exactly_one_match() {
        let body = "alpha beta gamma";
        assert_eq!(
            replace_unique(body, "beta", "BETA").unwrap(),
            "alpha BETA gamma"
        );
        // Absent, ambiguous, blank and body-emptying finds are all refused.
        assert!(replace_unique(body, "delta", "x").is_err());
        assert!(replace_unique("a a", "a", "b").is_err());
        assert!(replace_unique(body, "   ", "x").is_err());
        assert!(replace_unique("only", "only", "").is_err());
        assert!(replace_unique(body, "alpha beta gamma", " ").is_err());
        // A deletion (empty replacement) is a legitimate repair: this is the
        // collapse the doubled-heading incident needed on disk.
        let stray = "x\n\nAmended 2027-01-11: Amended 2027-01-14: y";
        assert_eq!(
            replace_unique(stray, "Amended 2027-01-14: ", "").unwrap(),
            "x\n\nAmended 2027-01-11: y"
        );
    }

    #[test]
    fn replace_in_body_repairs_record_text_without_digest_guard_interference() {
        let (dir, ks) = make_store();
        let body = "the clamp lives here\n\nAmended 2026-01-01: Amended 2026-02-02: stale\n\n\
                    full detail: .coding/knowledge/spec/2026-02-01-clamp.md";
        let rel = ks.write(MemoryRecordType::Spec, "clamp", body).unwrap();
        let path = format!(".coding/knowledge/{rel}");
        let before = parse_file(&rel, &read_file(&path, &dir)).unwrap();

        // The doubled heading collapses onto the one the tool stamped first.
        assert_eq!(
            ks.replace_in_body(&rel, "Amended 2026-02-02: ", "")
                .unwrap(),
            1
        );
        let after = parse_file(&rel, &read_file(&path, &dir)).unwrap();
        assert!(
            after.body.contains("Amended 2026-01-01: stale"),
            "{}",
            after.body
        );
        assert!(!after.body.contains("2026-02-02"), "{}", after.body);
        assert!(after
            .body
            .ends_with(".coding/knowledge/spec/2026-02-01-clamp.md"));
        assert!(after.body.contains("the clamp lives here"));
        // Front matter survives intact: the repair is body-only.
        assert_eq!(after.title, before.title);
        assert_eq!(after.status, before.status);
        assert_eq!(after.created, before.created);
        assert_eq!(after.supersedes, before.supersedes);
        assert_eq!(after.record_type, before.record_type);

        // This repair SHRINKS the body while it still ends in a pointer tail —
        // exactly the shape update()'s row-digest guard refuses, which is why
        // the repair path deliberately does not consult it.
        assert!(ks
            .update(
                &rel,
                None,
                Some("see .coding/knowledge/spec/2026-02-01-clamp.md"),
                None
            )
            .is_err());

        // Ambiguous, unknown-path and superseded targets are refused.
        assert!(ks.replace_in_body(&rel, "e", "E").is_err());
        assert!(ks.replace_in_body("spec/nope.md", "a", "b").is_err());
        ks.supersede(&rel, "clamp v2", "see the successor").unwrap();
        assert!(ks.replace_in_body(&rel, "Amended", "X").is_err());
    }

    #[test]
    fn supersede_flips_old_and_writes_successor() {
        let (dir, ks) = make_store();
        let old_rel = ks
            .write(MemoryRecordType::Decision, "Old storage", "old body")
            .unwrap();
        let new_rel = ks.supersede(&old_rel, "New storage", "new body").unwrap();
        assert_eq!(new_rel, "decision/2026-02-01-new-storage.md");
        // The successor carries `supersedes` pointing at the old slug.
        let succ_text = read_file(&format!(".coding/knowledge/{new_rel}"), &dir);
        let succ = parse_file(&new_rel, &succ_text).unwrap();
        assert_eq!(succ.supersedes.as_deref(), Some("2026-02-01-old-storage"));
        assert_eq!(succ.status, KnowledgeStatus::Live);
        assert_eq!(succ.body, "new body");
        // The old file flipped to superseded, content preserved.
        let old_text = read_file(&format!(".coding/knowledge/{old_rel}"), &dir);
        let old_rec = parse_file(&old_rel, &old_text).unwrap();
        assert_eq!(old_rec.status, KnowledgeStatus::Superseded);
        assert_eq!(old_rec.body, "old body");
    }

    #[test]
    fn supersede_dates_the_successor_from_the_clock_not_the_predecessor() {
        // F12 verification: the successor slug + front-matter `created`
        // carry the WRITE-TIME clock, never the predecessor's date — guards
        // the (disproven 2026-09-17 via git evidence) claim that the tool
        // copies the old record's date into the new filename.
        let (dir, ks) = make_store();
        let old_rel = ks
            .write(MemoryRecordType::Decision, "Dated old", "old body")
            .unwrap();
        assert_eq!(old_rel, "decision/2026-02-01-dated-old.md");
        let later = KnowledgeStore::with_clock(
            dir.path().join(".coding/knowledge"),
            || CLOCK + 86_400, // one day later — 2026-02-02 UTC
        );
        let new_rel = later.supersede(&old_rel, "Dated new", "new body").unwrap();
        assert_eq!(new_rel, "decision/2026-02-02-dated-new.md");
        let text = read_file(&format!(".coding/knowledge/{new_rel}"), &dir);
        let succ = parse_file(&new_rel, &text).unwrap();
        assert_eq!(succ.created.as_deref(), Some("2026-02-02"));
    }

    #[test]
    fn supersede_unknown_file_errors() {
        let (_dir, ks) = make_store();
        assert!(ks.supersede("decision/nope.md", "t", "b").is_err());
    }

    #[test]
    fn delete_removes_the_file() {
        let (dir, ks) = make_store();
        let rel = ks
            .write(MemoryRecordType::How, "checklist", "body")
            .unwrap();
        ks.delete(&rel).unwrap();
        assert!(!dir.path().join(".coding/knowledge").join(&rel).exists());
        assert!(ks.delete(&rel).is_err());
    }

    #[test]
    fn resolve_finds_existing_files() {
        let (_dir, ks) = make_store();
        let rel = ks.write(MemoryRecordType::Bug, "login crash", "b").unwrap();
        assert_eq!(
            ks.resolve(MemoryRecordType::Bug, "2026-02-01-login-crash"),
            Some(rel)
        );
        assert_eq!(ks.resolve(MemoryRecordType::Bug, "missing"), None);
    }

    // ── Provenance: sources + the write-time commit (plan 466cf90e) ──────

    /// A temp project that IS a git repository with one commit, plus that
    /// commit's sha: the stamped `commit` must come from git, never a guess.
    fn git_project() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("f.txt"), "x\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "init"]);
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout;
        (dir, String::from_utf8(head).unwrap().trim().to_string())
    }

    #[test]
    fn memory_write_records_sources_and_commit() {
        let (dir, head) = git_project();
        let ks = KnowledgeStore::with_clock(dir.path().join(".coding/knowledge"), || CLOCK);
        let rel = ks
            .write_with_sources(
                MemoryRecordType::Decision,
                "Sources ride along",
                "Body text.",
                None,
                &[
                    " test:memory_write_records_sources_and_commit ".to_string(),
                    "commit:0123456789abcdef0123456789abcdef01234567".to_string(),
                ],
            )
            .unwrap();
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        // Both sources land in the front matter, trimmed, order kept, after
        // `created` — and the write-time HEAD rides along as `commit`.
        assert!(
            text.contains(
                "sources = [\"test:memory_write_records_sources_and_commit\", \
                 \"commit:0123456789abcdef0123456789abcdef01234567\"]\n"
            ),
            "{text}"
        );
        assert!(text.contains(&format!("commit = \"{head}\"\n")), "{text}");
        let rec = parse_file(&rel, &text).unwrap();
        assert_eq!(
            rec.sources,
            vec![
                "test:memory_write_records_sources_and_commit".to_string(),
                "commit:0123456789abcdef0123456789abcdef01234567".to_string()
            ]
        );
        assert_eq!(rec.commit.as_deref(), Some(head.as_str()));
    }

    #[test]
    fn memory_write_refuses_an_unknown_source_form() {
        let (dir, ks) = make_store();
        for bad in ["http://x", "test:", "   ", "commit"] {
            let err = ks
                .write_with_sources(
                    MemoryRecordType::Spec,
                    "Bad provenance",
                    "b",
                    None,
                    &[bad.to_string()],
                )
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("commit:<sha>") && err.contains("transcript:<worker>#<seq>"),
                "the refusal for {bad:?} names the accepted forms: {err}"
            );
        }
        // Refused BEFORE the file write: nothing landed.
        assert!(!dir.path().join(".coding/knowledge/spec").exists());
    }

    #[test]
    fn memory_update_keeps_sources_unless_given() {
        let (dir, ks) = make_store();
        let rel = ks
            .write_with_sources(
                MemoryRecordType::Spec,
                "Sources on a spec",
                "Body.",
                None,
                &[
                    "file:src/a.rs".to_string(),
                    "  test:foo  ".to_string(),
                    "test:foo".to_string(),
                ],
            )
            .unwrap();
        let rec = parse_file(&rel, &read_file(&format!(".coding/knowledge/{rel}"), &dir)).unwrap();
        // Written trimmed, deduped, in order.
        assert_eq!(
            rec.sources,
            vec!["file:src/a.rs".to_string(), "test:foo".to_string()]
        );
        // No `sources` argument: the update KEEPS them.
        let kept = ks.update(&rel, None, Some("New body."), None).unwrap();
        let text = read_file(&format!(".coding/knowledge/{kept}"), &dir);
        let rec = parse_file(&kept, &text).unwrap();
        assert_eq!(
            rec.sources,
            vec!["file:src/a.rs".to_string(), "test:foo".to_string()]
        );
        // `sources` given: they are REPLACED (not merged).
        let replaced = ks
            .update_with_sources(&rel, None, None, None, Some(&["plan:abcd1234".to_string()]))
            .unwrap();
        let text = read_file(&format!(".coding/knowledge/{replaced}"), &dir);
        let rec = parse_file(&replaced, &text).unwrap();
        assert_eq!(rec.sources, vec!["plan:abcd1234".to_string()]);
        assert_eq!(rec.body, "New body.");
        // An empty list clears them entirely (the field is omitted again).
        ks.update_with_sources(&rel, None, None, None, Some(&[]))
            .unwrap();
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        assert!(parse_file(&rel, &text).unwrap().sources.is_empty());
        assert!(!text.contains("sources ="), "{text}");
    }

    #[test]
    fn a_record_without_sources_still_parses() {
        // An old-format file: no `sources`, no `commit` — it loads unchanged.
        let text = "+++\ntitle = \"Old record\"\ncreated = \"2026-01-02\"\n+++\nold body\n";
        let rec = parse_file("spec/2026-01-02-old-record.md", text).unwrap();
        assert!(rec.sources.is_empty());
        assert_eq!(rec.commit, None);
        assert_eq!(rec.body, "old body");
        // A hand-edited file with noise still parses: parsing repairs, it
        // never refuses — the write path is where a form is refused.
        let noisy = "+++\ntitle = \"t\"\nsources = [\"test:a\", \" test:a \", \"\", \"  \"]\n\
                     commit = \"  \"\n+++\nb\n";
        let rec = parse_file("spec/2026-01-02-t.md", noisy).unwrap();
        assert_eq!(rec.sources, vec!["test:a".to_string()]);
        assert_eq!(rec.commit, None);
    }

    #[test]
    fn sources_do_not_make_a_record_plan_scoped() {
        use crate::memory::plan_scope;
        use crate::memory::types::MemoryTier;
        let (dir, ks) = make_store();
        let rel = ks
            .write_with_sources(
                MemoryRecordType::Decision,
                "A durable decision",
                "The decision stands on its own.",
                None,
                &["plan:abcd1234".to_string(), "file:src/a.rs".to_string()],
            )
            .unwrap();
        let text = read_file(&format!(".coding/knowledge/{rel}"), &dir);
        let rec = parse_file(&rel, &text).unwrap();
        // The front matter is not the body: the plan-scope detector reads the
        // title and the body only, so a `plan:` SOURCE never demotes a durable
        // record to a plan note (plan 466cf90e).
        assert!(!plan_scope::scoped_tier(
            MemoryTier::Semantic,
            &rec.typed_title(),
            &rec.body
        )
        .is_scoped());
        // Sanity: the same id in the BODY is still a plan reference.
        assert!(
            plan_scope::scoped_tier(MemoryTier::Semantic, "DECISION: x", "Plan abcd1234 did it")
                .is_scoped()
        );
    }
}
