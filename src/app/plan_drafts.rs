// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Held plan drafts: the argument JSON of a refused `plan_create`.
//!
//! The plan gates are valuable but a refusal used to cost the lead the whole
//! plan again — plans are 7–19 kB of steps, and the lead had to resend all of
//! it to fix one step or one missing spec delta. A refusal now holds the
//! submitted arguments as a draft under `.coding/tmp/plan-drafts/` (already
//! git-ignored) and names the draft id. The retry sends the draft id plus only
//! the fields to change; [`resolve_draft`] merges the two before any parsing,
//! and `step_edits` patches single steps of the held plan.
//!
//! Drafts are raw argument JSON, never board rows: a refusal still writes no
//! plan file and no board entry. They expire after seven days, and every save
//! prunes the expired ones.
//!
//! The same folder also holds the Markdown files `plan_create` and
//! `plan_update` read their prose from (`from_file`): a plan written with a
//! file tool needs no JSON escaping. [`resolve_plan_file`] expands such a call
//! into the ordinary prose arguments before anything else reads them; the file
//! itself is never changed or deleted.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::tool::agent::sandbox::Sandbox;

/// The draft folder, relative to the project root.
pub const DRAFTS_DIR: &str = ".coding/tmp/plan-drafts";

/// How long a held draft survives after its last write.
const DRAFT_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The folder a project's held drafts live in.
fn drafts_dir(root: &Path) -> PathBuf {
    root.join(DRAFTS_DIR)
}

/// A fresh draft id: eight lowercase hex characters.
fn fresh_id() -> String {
    uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect()
}

/// Whether `id` is a well-formed draft id (eight lowercase hex characters).
/// Ids are used as file names, so anything else never reaches the filesystem.
fn is_draft_id(id: &str) -> bool {
    id.len() == 8
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The path of a draft, or `None` when `id` is not a well-formed draft id.
fn draft_path(root: &Path, id: &str) -> Option<PathBuf> {
    is_draft_id(id).then(|| drafts_dir(root).join(format!("{id}.json")))
}

/// The error for a draft id that is unknown, malformed or expired.
fn unknown_draft(id: &str) -> String {
    format!("unknown plan draft {id} (drafts expire after 7 days); send the whole plan")
}

/// Hold a refused `plan_create`'s arguments as a draft and return its id.
///
/// Writes `.coding/tmp/plan-drafts/<id>.json` (pretty JSON) with the
/// `draft_id` and `step_edits` keys removed — a draft holds fields, not a
/// pending patch. `id` reuses an existing draft id, so a refusal of a resumed
/// retry overwrites the same draft; a missing or malformed id gets a fresh
/// eight-hex one. Every save prunes drafts older than seven days.
///
/// # Errors
///
/// Propagates the directory-creation and file-write errors.
pub fn save_draft(root: &Path, args: &Value, id: Option<&str>) -> std::io::Result<String> {
    let dir = drafts_dir(root);
    std::fs::create_dir_all(&dir)?;
    let id = match id.filter(|id| is_draft_id(id)) {
        Some(id) => id.to_string(),
        None => fresh_id(),
    };
    let mut body = args.clone();
    if let Some(object) = body.as_object_mut() {
        object.remove("draft_id");
        object.remove("step_edits");
    }
    let text = serde_json::to_string_pretty(&body)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    std::fs::write(dir.join(format!("{id}.json")), text)?;
    prune(&dir);
    Ok(id)
}

/// Merge a `plan_create` call with the draft it names.
///
/// Arguments without a `draft_id` are returned unchanged. Otherwise the draft
/// is loaded and the call's own top-level fields replace the draft's;
/// `step_edits` (`[{"step": N, "text": "..."}]`, 1-based) replaces single
/// steps of the merged steps array. The merged arguments keep `draft_id` (so
/// the tool knows which draft to overwrite or delete) and never keep
/// `step_edits`. A step past the end of the plan is an error, never an
/// append — the lead sends `steps` whole to add steps.
///
/// # Errors
///
/// A malformed, unknown or expired id; a draft that is not a JSON object; or a
/// bad `step_edits` entry, naming the step and the plan's step count.
pub fn resolve_draft(root: &Path, args: Value) -> Result<Value, String> {
    let Some(id) = args
        .get("draft_id")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Ok(args);
    };
    let path = draft_path(root, &id).ok_or_else(|| unknown_draft(&id))?;
    let text = std::fs::read_to_string(&path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => unknown_draft(&id),
        _ => format!("could not read plan draft {id}: {error}"),
    })?;
    if expired(&path) {
        let _ = std::fs::remove_file(&path);
        return Err(unknown_draft(&id));
    }
    let draft: Value = serde_json::from_str(&text)
        .map_err(|error| format!("plan draft {id} is not valid JSON: {error}"))?;
    let mut merged = draft
        .as_object()
        .cloned()
        .ok_or_else(|| format!("plan draft {id} is not a JSON object"))?;
    let incoming = args
        .as_object()
        .ok_or_else(|| "plan_create arguments must be a JSON object".to_string())?;
    let mut edits = Vec::new();
    for (key, value) in incoming {
        match key.as_str() {
            "draft_id" => {}
            "step_edits" => {
                edits = value.as_array().cloned().ok_or_else(|| {
                    "step_edits must be an array of {\"step\": N, \"text\": \"...\"} objects"
                        .to_string()
                })?
            }
            _ => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    merged.remove("step_edits");
    if !edits.is_empty() {
        apply_step_edits(&mut merged, &edits)?;
    }
    merged.insert("draft_id".to_string(), Value::String(id));
    Ok(Value::Object(merged))
}

/// Patch single steps of the merged arguments in place, per [`resolve_draft`].
fn apply_step_edits(merged: &mut Map<String, Value>, edits: &[Value]) -> Result<(), String> {
    let count = merged
        .get("steps")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    for edit in edits {
        let Some(object) = edit.as_object() else {
            return Err(format!(
                "step_edits entries must be objects {{\"step\": N, \"text\": \"...\"}}; \
                 the plan draft has {count} steps"
            ));
        };
        let Some(step) = object
            .get("step")
            .and_then(Value::as_u64)
            .filter(|step| *step >= 1)
        else {
            return Err(format!(
                "a step_edits entry needs \"step\" as an integer of 1 or more; \
                 the plan draft has {count} steps"
            ));
        };
        if step as usize > count {
            return Err(format!(
                "step_edits names step {step}, but the plan draft has {count} steps; \
                 send `steps` whole to add steps"
            ));
        }
        let Some(text) = object.get("text").and_then(Value::as_str) else {
            return Err(format!(
                "the step_edits entry for step {step} needs a \"text\" string; \
                 the plan draft has {count} steps"
            ));
        };
        if let Some(slot) = merged
            .get_mut("steps")
            .and_then(Value::as_array_mut)
            .and_then(|steps| steps.get_mut(step as usize - 1))
        {
            *slot = Value::String(text.to_string());
        }
    }
    Ok(())
}

/// Remove a draft after a successful create. Best-effort: a leftover file is
/// pruned seven days later, so a failed removal never fails the create.
pub fn discard_draft(root: &Path, id: &str) {
    if let Some(path) = draft_path(root, id) {
        let _ = std::fs::remove_file(path);
    }
}

/// The sentence every draft-holding refusal appends, so the lead knows the
/// plan is kept and how to retry with only the fields that change.
pub fn retry_hint(id: &str) -> String {
    format!(
        "Held as draft {id}: retry with plan_create {{\"draft_id\":\"{id}\"}} plus only the \
         fields to change (step_edits [{{\"step\":N,\"text\":...}}] replaces single steps)."
    )
}

// ── Markdown plan files (`from_file`) ─────────────────────────────────────

/// The `##` headings that switch sections of a Markdown plan file. Every other
/// line — including other `##` and `###` headings — belongs to the section it
/// sits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileSection {
    Goal,
    Context,
    Steps,
    Interfaces,
    Acceptance,
}

impl FileSection {
    /// The section a line switches to, when it is exactly a section heading.
    fn from_heading(line: &str) -> Option<Self> {
        match line.trim_end() {
            "## Goal" => Some(Self::Goal),
            "## Context" => Some(Self::Context),
            "## Steps" => Some(Self::Steps),
            "## Interfaces" => Some(Self::Interfaces),
            "## Acceptance scenarios" => Some(Self::Acceptance),
            _ => None,
        }
    }

    /// The heading text, for refusals.
    fn heading(self) -> &'static str {
        match self {
            Self::Goal => "## Goal",
            Self::Context => "## Context",
            Self::Steps => "## Steps",
            Self::Interfaces => "## Interfaces",
            Self::Acceptance => "## Acceptance scenarios",
        }
    }
}

/// One line of a section, and whether it sits in a fenced code block (the
/// fence lines included). A fenced line is never a heading or a bullet.
#[derive(Debug, Clone, Copy)]
struct FileLine<'a> {
    text: &'a str,
    fenced: bool,
}

/// The prose fields a Markdown plan file supplies.
#[derive(Debug, Default)]
struct PlanFileFields {
    title: Option<String>,
    goal: Option<String>,
    context: Option<String>,
    steps: Vec<String>,
    interfaces: Vec<String>,
    acceptance: Vec<String>,
}

impl PlanFileFields {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.goal.is_none()
            && self.context.is_none()
            && self.steps.is_empty()
            && self.interfaces.is_empty()
            && self.acceptance.is_empty()
    }
}

/// The fence a line opens: its marker character and the marker's length.
/// A backtick fence's info string cannot hold a backtick, so inline code that
/// happens to start a line is not a fence.
fn opening_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = trimmed.chars().take_while(|c| *c == marker).count();
    let info = &trimmed[length..];
    (length >= 3 && !(marker == '`' && info.contains('`'))).then_some((marker, length))
}

/// Whether a line closes the fence `(marker, length)`: the same marker at
/// least as long, with nothing after it.
fn closes_fence(line: &str, (marker, length): (char, usize)) -> bool {
    let trimmed = line.trim();
    let run = trimmed.chars().take_while(|c| *c == marker).count();
    run >= length && trimmed[run..].is_empty()
}

/// The lines of one section's text with leading and trailing blank lines
/// removed and the end trimmed; inner lines are kept verbatim.
fn block_text(lines: &[&str]) -> String {
    let start = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    lines[start..].join("\n").trim_end().to_string()
}

/// Split a Markdown plan file into its title and its sections' lines.
///
/// Only the first `# ` line before the first section heading is the title: a
/// later `# ` line belongs to the section it sits in, like every other line
/// that is not one of the exact section headings. Lines in a fenced code block
/// never switch sections. Text before the first heading is not used.
fn split_plan_file(text: &str) -> (Option<String>, Vec<(FileSection, Vec<FileLine<'_>>)>) {
    let mut title = None;
    let mut sections: Vec<(FileSection, Vec<FileLine<'_>>)> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    for line in text.lines() {
        if let Some(open) = fence {
            if closes_fence(line, open) {
                fence = None;
            }
            if let Some((_, lines)) = sections.last_mut() {
                lines.push(FileLine {
                    text: line,
                    fenced: true,
                });
            }
            continue;
        }
        if let Some(section) = FileSection::from_heading(line) {
            sections.push((section, Vec::new()));
            continue;
        }
        let opens = opening_fence(line);
        fence = opens;
        match sections.last_mut() {
            Some((_, lines)) => lines.push(FileLine {
                text: line,
                fenced: opens.is_some(),
            }),
            None if title.is_none() && opens.is_none() => {
                if let Some(heading) = line.strip_prefix("# ") {
                    let heading = heading.trim();
                    if !heading.is_empty() {
                        title = Some(heading.to_string());
                    }
                }
            }
            None => {}
        }
    }
    (title, sections)
}

/// The steps of a `## Steps` section: each unfenced `### <header>` line starts
/// a step whose text runs to the next one. A step becomes `**<header>** <body>`.
fn file_steps(lines: &[FileLine<'_>], path: &str) -> Result<Vec<String>, String> {
    let mut steps = Vec::new();
    let mut current: Option<(&str, Vec<&str>)> = None;
    for line in lines {
        match line.text.strip_prefix("### ").filter(|_| !line.fenced) {
            Some(header) => {
                if let Some((earlier, body)) = current.take() {
                    push_step(&mut steps, earlier, &body);
                }
                current = Some((header, Vec::new()));
            }
            None => match current.as_mut() {
                Some((_, body)) => body.push(line.text),
                None if line.text.trim().is_empty() => {}
                None => {
                    return Err(format!(
                        "from_file '{path}': the text under {} must sit under a '### <header>' \
                         line, one per step",
                        FileSection::Steps.heading()
                    ))
                }
            },
        }
    }
    if let Some((header, body)) = current {
        push_step(&mut steps, header, &body);
    }
    Ok(steps)
}

/// Add the step `**<header>** <body>` (trimmed) to `steps`; a header that is
/// already bold is not wrapped again, and a step with neither is dropped.
fn push_step(steps: &mut Vec<String>, header: &str, body: &[&str]) {
    let body = block_text(body);
    let body = body.trim();
    let header = header.trim();
    let bold = header.len() > 4 && header.starts_with("**") && header.ends_with("**");
    let step = match (header.is_empty(), body.is_empty()) {
        (true, true) => return,
        (true, false) => body.to_string(),
        (false, true) if bold => header.to_string(),
        (false, true) => format!("**{header}**"),
        (false, false) if bold => format!("{header} {body}"),
        (false, false) => format!("**{header}** {body}"),
    };
    steps.push(step);
}

/// The entries of a `## Interfaces` or `## Acceptance scenarios` section: each
/// unfenced top-level `- ` bullet is one entry; indented and other lines
/// continue the entry above.
fn file_bullets(
    lines: &[FileLine<'_>],
    section: FileSection,
    path: &str,
) -> Result<Vec<String>, String> {
    let mut entries: Vec<Vec<&str>> = Vec::new();
    for line in lines {
        match line.text.strip_prefix("- ").filter(|_| !line.fenced) {
            Some(first) => entries.push(vec![first]),
            None => match entries.last_mut() {
                Some(entry) => entry.push(line.text),
                None if line.text.trim().is_empty() => {}
                None => {
                    return Err(format!(
                        "from_file '{path}': {} must be a list of '- ' bullets, one entry each",
                        section.heading()
                    ))
                }
            },
        }
    }
    Ok(entries
        .iter()
        .map(|entry| block_text(entry).trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect())
}

/// Parse the text of a Markdown plan file into the prose fields it supplies.
///
/// Format: a `# <title>` line, then any of `## Goal`, `## Context`,
/// `## Steps` (each step under a `### <header>` line), `## Interfaces` and
/// `## Acceptance scenarios` (each a list of top-level `- ` bullets).
fn parse_plan_file(text: &str, path: &str) -> Result<PlanFileFields, String> {
    let (title, sections) = split_plan_file(text);
    let mut fields = PlanFileFields {
        title,
        ..PlanFileFields::default()
    };
    for (section, lines) in &sections {
        let plain: Vec<&str> = lines.iter().map(|line| line.text).collect();
        match section {
            FileSection::Goal => {
                let goal = block_text(&plain);
                if !goal.is_empty() {
                    let joined = match fields.goal.take() {
                        Some(earlier) => format!("{earlier}\n{goal}"),
                        None => goal,
                    };
                    fields.goal = Some(joined);
                }
            }
            FileSection::Context => {
                let context = block_text(&plain);
                if !context.is_empty() {
                    let joined = match fields.context.take() {
                        Some(earlier) => format!("{earlier}\n\n{context}"),
                        None => context,
                    };
                    fields.context = Some(joined);
                }
            }
            FileSection::Steps => fields.steps.extend(file_steps(lines, path)?),
            FileSection::Interfaces => fields
                .interfaces
                .extend(file_bullets(lines, *section, path)?),
            FileSection::Acceptance => fields
                .acceptance
                .extend(file_bullets(lines, *section, path)?),
        }
    }
    Ok(fields)
}

/// The refusal for a `from_file` that is not a Markdown file under the drafts
/// folder; it names the path as the caller wrote it.
fn plan_file_refusal(path: &str, why: &str) -> String {
    format!("from_file '{path}' {why}: it must be a .md file under {DRAFTS_DIR} in this project")
}

/// Read the Markdown plan file `path` names, after checking it lies under the
/// project's drafts folder and ends in `.md`.
fn read_plan_file(root: &Path, path: &str) -> Result<String, String> {
    if path.trim().is_empty() {
        return Err(plan_file_refusal(path, "is empty"));
    }
    let sandbox = Sandbox::new(root)
        .map_err(|error| plan_file_refusal(path, &format!("cannot be resolved ({error})")))?;
    let resolved = sandbox
        .validate(Path::new(path))
        .map_err(|error| plan_file_refusal(path, &format!("cannot be used ({error})")))?;
    let folder = sandbox
        .root()
        .join(DRAFTS_DIR)
        .canonicalize()
        .map_err(|_| {
            plan_file_refusal(path, "is not in the drafts folder, which does not exist")
        })?;
    if !resolved.starts_with(&folder) {
        return Err(plan_file_refusal(path, "is outside the drafts folder"));
    }
    let markdown = resolved
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
    if !markdown {
        return Err(plan_file_refusal(path, "is not a .md file"));
    }
    let text = std::fs::read_to_string(&resolved)
        .map_err(|error| format!("could not read from_file '{path}': {error}"))?;
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Err(format!("from_file '{path}' is empty"));
    }
    Ok(text.to_string())
}

/// Whether `args` leaves `key` unset (absent or null), so a file may fill it.
fn unset(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).is_none_or(Value::is_null)
}

/// Expand a `from_file` argument of `plan_create` (or, with `update`,
/// `plan_update`) into the prose arguments the file supplies.
///
/// `from_file` is a project-relative path to a Markdown file under
/// `.coding/tmp/plan-drafts` (see [`parse_plan_file`] for the format). Arguments
/// without `from_file` are returned unchanged. Otherwise the file is read and
/// each field it supplies is inserted unless the call already sets it —
/// explicit JSON fields win — and `from_file` is removed. The file is never
/// changed or deleted.
///
/// For `plan_create` the fields are `title`, `goal`, `context`, `steps`,
/// `interfaces` and `acceptance_scenarios`. For `plan_update` they are
/// `context_append` (from Context), `add_steps` (Steps),
/// `add_acceptance_scenarios` (Acceptance scenarios) and `interface`
/// (Interfaces, entries joined by a blank line); a file with a title line or a
/// Goal section is refused there.
///
/// # Errors
///
/// A path that is not a `.md` file under the drafts folder, an unreadable or
/// empty file, a file that supplies no field, malformed steps or bullets, or a
/// title or goal in an update file. Each message names the path.
pub fn resolve_plan_file(root: &Path, args: Value, update: bool) -> Result<Value, String> {
    let mut object = match args {
        Value::Object(object) if object.contains_key("from_file") => object,
        other => return Ok(other),
    };
    let path = match object.get("from_file") {
        Some(Value::String(path)) => path.clone(),
        Some(Value::Null) | None => {
            object.remove("from_file");
            return Ok(Value::Object(object));
        }
        Some(other) => {
            return Err(format!(
                "from_file must be a path string under {DRAFTS_DIR}, not {other}"
            ))
        }
    };
    let text = read_plan_file(root, &path)?;
    let fields = parse_plan_file(&text, &path)?;
    if update && (fields.title.is_some() || fields.goal.is_some()) {
        return Err(
            "plan_update cannot change the title or goal; remove them from the file".to_string(),
        );
    }
    if fields.is_empty() {
        return Err(format!(
            "from_file '{path}' supplies no plan field: expected a '# <title>' line and \
             '## Goal', '## Context', '## Steps', '## Interfaces' or '## Acceptance scenarios' \
             sections"
        ));
    }
    let mut put = |key: &str, value: Value| {
        if unset(&object, key) {
            object.insert(key.to_string(), value);
        }
    };
    let strings =
        |entries: Vec<String>| Value::Array(entries.into_iter().map(Value::String).collect());
    if update {
        if let Some(context) = fields.context {
            put("context_append", Value::String(context));
        }
        if !fields.steps.is_empty() {
            put("add_steps", strings(fields.steps));
        }
        if !fields.acceptance.is_empty() {
            put("add_acceptance_scenarios", strings(fields.acceptance));
        }
        if !fields.interfaces.is_empty() {
            put("interface", Value::String(fields.interfaces.join("\n\n")));
        }
    } else {
        if let Some(title) = fields.title {
            put("title", Value::String(title));
        }
        if let Some(goal) = fields.goal {
            put("goal", Value::String(goal));
        }
        if let Some(context) = fields.context {
            put("context", Value::String(context));
        }
        if !fields.steps.is_empty() {
            put("steps", strings(fields.steps));
        }
        if !fields.interfaces.is_empty() {
            put("interfaces", strings(fields.interfaces));
        }
        if !fields.acceptance.is_empty() {
            put("acceptance_scenarios", strings(fields.acceptance));
        }
    }
    object.remove("from_file");
    Ok(Value::Object(object))
}

/// Whether a draft file has outlived [`DRAFT_TTL`]. A future mtime (clock
/// skew) counts as fresh, never as expired.
fn expired(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map(|modified| {
            SystemTime::now()
                .duration_since(modified)
                .map(|age| age > DRAFT_TTL)
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// Prune drafts older than [`DRAFT_TTL`] with the real clock.
fn prune(dir: &Path) {
    prune_with(dir, SystemTime::now());
}

/// Prune drafts older than [`DRAFT_TTL`] relative to `now` — the clock is a
/// parameter so a test can age the folder without touching file mtimes.
fn prune_with(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) else {
            continue;
        };
        let old = now
            .duration_since(modified)
            .map(|age| age > DRAFT_TTL)
            .unwrap_or(false);
        if old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft_id_of(resolved: &Value) -> &str {
        resolved
            .get("draft_id")
            .and_then(Value::as_str)
            .expect("the merged arguments keep draft_id")
    }

    #[test]
    fn draft_fields_replace_and_step_edits_patch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let args = json!({
            "title": "Importer",
            "goal": "Fix the importer",
            "context": "Rows vanish in src/import.rs.",
            "steps": ["Fix src/import.rs", "Test the importer", "Ship it"],
        });
        let id = save_draft(root, &args, None).unwrap();
        assert_eq!(id.len(), 8, "{id}");

        let merged = resolve_draft(
            root,
            json!({
                "draft_id": id,
                "title": "Importer fix",
                "goal": "Ship the importer fix",
                "context": "Rows vanish in src/import.rs when a cell is empty.",
                "step_edits": [
                    {"step": 2, "text": "Test tests/import.rs"},
                    {"step": 3, "text": "Ship src/import.rs"},
                ],
            }),
        )
        .unwrap();
        assert_eq!(draft_id_of(&merged), id);
        assert_eq!(merged["title"], json!("Importer fix"));
        assert_eq!(merged["goal"], json!("Ship the importer fix"));
        assert_eq!(merged["steps"][0], json!("Fix src/import.rs"));
        assert_eq!(merged["steps"][1], json!("Test tests/import.rs"));
        assert_eq!(merged["steps"][2], json!("Ship src/import.rs"));
        assert!(
            merged.get("step_edits").is_none(),
            "merged arguments never keep step_edits: {merged}"
        );

        // Without a draft id the arguments pass through untouched.
        let plain = json!({"title": "T", "steps": ["a src/x.rs"]});
        let merged = resolve_draft(root, plain.clone()).unwrap();
        assert_eq!(merged, plain);
    }

    #[test]
    fn an_unknown_draft_id_is_refused_plainly() {
        let dir = tempfile::tempdir().unwrap();
        let error = resolve_draft(dir.path(), json!({"draft_id": "deadbeef"})).unwrap_err();
        assert!(error.contains("unknown plan draft deadbeef"), "{error}");
        assert!(error.contains("send the whole plan"), "{error}");

        // A malformed id is never used as a path.
        let error = resolve_draft(dir.path(), json!({"draft_id": "../escape"})).unwrap_err();
        assert!(error.contains("unknown plan draft"), "{error}");
    }

    #[test]
    fn a_step_edit_past_the_end_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let id = save_draft(root, &json!({"title": "T", "steps": ["a src/x.rs"]}), None).unwrap();
        let error = resolve_draft(
            root,
            json!({"draft_id": id, "step_edits": [{"step": 3, "text": "more src/y.rs"}]}),
        )
        .unwrap_err();
        assert!(error.contains("step 3"), "{error}");
        assert!(error.contains("1 steps"), "{error}");

        let error =
            resolve_draft(root, json!({"draft_id": id, "step_edits": [{"step": 1}]})).unwrap_err();
        assert!(error.contains("step 1"), "{error}");
        assert!(error.contains("text"), "{error}");
    }

    /// Write a Markdown plan file into the drafts folder; returns its
    /// project-relative path.
    fn write_plan_file(root: &Path, name: &str, text: &str) -> String {
        let folder = drafts_dir(root);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(name), text).unwrap();
        format!("{DRAFTS_DIR}/{name}")
    }

    /// A plan file that exercises every section: a `###` heading and a fenced
    /// block with quotes, backticks and section-looking lines inside Context,
    /// a fenced `###` line inside a step, and multi-line interface bullets.
    const PLAN_FILE: &str = r###"# Importer fix

## Goal
Fix the importer so empty cells keep their rows.

## Context
Rows vanish in `src/import.rs` when a cell is "empty".

### Why it matters
Users lose 'data' silently.

```rust
let cell = "a `b` 'c'";
## Goal
# not a title
```

## Steps
### Fix the importer
Edit src/import.rs so `read_row` keeps "blank" cells:

```rust
let kept = row.iter().map(|c| c.trim_matches('"')).collect::<Vec<_>>();
### not a step
```

Done: cargo test --lib import.

### Test the importer
Add tests/import.rs with `blank_cells_keep_their_rows`.

## Interfaces
- `src/import.rs` exports `read_row` as `pub fn`.
  The step 2 tests call it.
- `tests/import.rs` owns the fixtures.

## Acceptance scenarios
- A file with a blank cell imports every row.
- The CLI prints "3 rows" for the fixture.
"###;

    #[test]
    fn a_plan_file_supplies_the_prose_fields() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = write_plan_file(root, "importer.md", PLAN_FILE);

        let resolved = resolve_plan_file(
            root,
            json!({"from_file": path, "kind": "implementation"}),
            false,
        )
        .unwrap();
        assert_eq!(resolved["title"], json!("Importer fix"));
        assert_eq!(
            resolved["goal"],
            json!("Fix the importer so empty cells keep their rows.")
        );
        assert_eq!(
            resolved["context"],
            json!(
                "Rows vanish in `src/import.rs` when a cell is \"empty\".\n\n\
                 ### Why it matters\nUsers lose 'data' silently.\n\n\
                 ```rust\nlet cell = \"a `b` 'c'\";\n## Goal\n# not a title\n```"
            )
        );
        assert_eq!(
            resolved["steps"],
            json!([
                "**Fix the importer** Edit src/import.rs so `read_row` keeps \"blank\" cells:\n\n\
                 ```rust\nlet kept = row.iter().map(|c| c.trim_matches('\"')).collect::<Vec<_>>();\n\
                 ### not a step\n```\n\nDone: cargo test --lib import.",
                "**Test the importer** Add tests/import.rs with `blank_cells_keep_their_rows`.",
            ])
        );
        assert_eq!(
            resolved["interfaces"],
            json!([
                "`src/import.rs` exports `read_row` as `pub fn`.\n  The step 2 tests call it.",
                "`tests/import.rs` owns the fixtures.",
            ])
        );
        assert_eq!(
            resolved["acceptance_scenarios"],
            json!([
                "A file with a blank cell imports every row.",
                "The CLI prints \"3 rows\" for the fixture.",
            ])
        );
        assert_eq!(
            resolved["kind"],
            json!("implementation"),
            "other fields stay"
        );
        assert!(
            resolved.get("from_file").is_none(),
            "from_file is removed: {resolved}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(&path)).unwrap(),
            PLAN_FILE,
            "the file is never changed"
        );

        // Without from_file the arguments pass through untouched.
        let plain = json!({"title": "T", "steps": ["a src/x.rs"]});
        assert_eq!(
            resolve_plan_file(root, plain.clone(), false).unwrap(),
            plain
        );
    }

    #[test]
    fn explicit_json_fields_win_over_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = write_plan_file(root, "importer.md", PLAN_FILE);

        let resolved = resolve_plan_file(
            root,
            json!({
                "from_file": path,
                "title": "Explicit title",
                "steps": ["Explicit step src/x.rs"],
                "context": null,
            }),
            false,
        )
        .unwrap();
        assert_eq!(resolved["title"], json!("Explicit title"));
        assert_eq!(resolved["steps"], json!(["Explicit step src/x.rs"]));
        assert_eq!(
            resolved["goal"],
            json!("Fix the importer so empty cells keep their rows."),
            "a field the call does not set comes from the file"
        );
        assert!(
            resolved["context"]
                .as_str()
                .is_some_and(|context| context.starts_with("Rows vanish")),
            "a null field counts as unset: {resolved}"
        );
        assert!(resolved.get("from_file").is_none());
    }

    #[test]
    fn a_plan_file_outside_the_drafts_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_plan_file(root, "inside.md", PLAN_FILE);
        write_plan_file(root, "notes.txt", PLAN_FILE);
        // A Markdown file next to the drafts folder, one level up and at the root.
        std::fs::write(root.join(".coding/tmp/escape.md"), PLAN_FILE).unwrap();
        std::fs::write(root.join("root.md"), PLAN_FILE).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("elsewhere.md"), PLAN_FILE).unwrap();
        let absolute = elsewhere
            .path()
            .join("elsewhere.md")
            .to_string_lossy()
            .to_string();

        for path in [
            format!("{DRAFTS_DIR}/../escape.md"),
            "root.md".to_string(),
            "../root.md".to_string(),
            absolute,
            format!("{DRAFTS_DIR}/notes.txt"),
            format!("{DRAFTS_DIR}/missing.md"),
        ] {
            for update in [false, true] {
                let error = resolve_plan_file(root, json!({"from_file": path.clone()}), update)
                    .unwrap_err();
                assert!(error.contains(&path), "the refusal names {path}: {error}");
            }
        }
        let error = resolve_plan_file(root, json!({"from_file": "root.md"}), false).unwrap_err();
        assert!(error.contains(DRAFTS_DIR), "{error}");
        let error = resolve_plan_file(
            root,
            json!({"from_file": format!("{DRAFTS_DIR}/notes.txt")}),
            false,
        )
        .unwrap_err();
        assert!(error.contains("is not a .md file"), "{error}");
        let error = resolve_plan_file(root, json!({"from_file": 7}), false).unwrap_err();
        assert!(error.contains("from_file"), "{error}");

        // The same file inside the folder is fine.
        let ok = resolve_plan_file(
            root,
            json!({"from_file": format!("{DRAFTS_DIR}/inside.md")}),
            false,
        )
        .unwrap();
        assert_eq!(ok["title"], json!("Importer fix"));
    }

    #[test]
    fn an_update_file_with_a_goal_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let with_goal = write_plan_file(
            root,
            "goal.md",
            "## Goal\nChange it.\n\n## Context\nMore.\n",
        );
        let with_title = write_plan_file(root, "title.md", "# New title\n\n## Context\nMore.\n");
        for path in [with_goal, with_title] {
            let error = resolve_plan_file(root, json!({"plan_id": "p1", "from_file": path}), true)
                .unwrap_err();
            assert_eq!(
                error,
                "plan_update cannot change the title or goal; remove them from the file"
            );
        }

        // A title-less, goal-less file maps onto plan_update's fields.
        let path = write_plan_file(
            root,
            "update.md",
            "## Context\nMore intent.\n\n## Steps\n### Add docs\nEdit docs/x.md.\n\n\
             ## Interfaces\n- first\n- second\n\n## Acceptance scenarios\n- It works.\n",
        );
        let resolved = resolve_plan_file(
            root,
            json!({"plan_id": "p1", "from_file": path, "progress": "kept"}),
            true,
        )
        .unwrap();
        assert_eq!(resolved["plan_id"], json!("p1"));
        assert_eq!(resolved["progress"], json!("kept"));
        assert_eq!(resolved["context_append"], json!("More intent."));
        assert_eq!(
            resolved["add_steps"],
            json!(["**Add docs** Edit docs/x.md."])
        );
        assert_eq!(resolved["interface"], json!("first\n\nsecond"));
        assert_eq!(resolved["add_acceptance_scenarios"], json!(["It works."]));
        assert!(resolved.get("from_file").is_none());
        assert!(resolved.get("title").is_none() && resolved.get("steps").is_none());
    }

    #[test]
    fn a_hash_line_inside_context_neither_changes_the_title_nor_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = write_plan_file(
            root,
            "hash.md",
            "# Real title\n\n## Goal\nA goal.\n\n## Context\nBefore.\n\n# Findings\nAfter.\n",
        );
        let resolved = resolve_plan_file(root, json!({"from_file": path}), false).unwrap();
        assert_eq!(resolved["title"], json!("Real title"));
        assert_eq!(resolved["context"], json!("Before.\n\n# Findings\nAfter."));

        // Without a title line a later `# ` line is never taken as the title.
        let path = write_plan_file(root, "no-title.md", "## Context\n# Findings\nAfter.\n");
        let resolved = resolve_plan_file(root, json!({"from_file": path}), false).unwrap();
        assert!(resolved.get("title").is_none(), "{resolved}");
        assert_eq!(resolved["context"], json!("# Findings\nAfter."));
    }

    #[test]
    fn an_empty_or_fieldless_plan_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let empty = write_plan_file(root, "empty.md", "  \n\n");
        let fieldless = write_plan_file(root, "fieldless.md", "Just some prose.\n\n## Notes\nx\n");
        let loose_steps =
            write_plan_file(root, "loose.md", "## Steps\nA step with no ### header.\n");
        let loose_bullets =
            write_plan_file(root, "bullets.md", "## Interfaces\nNot a bullet list.\n");
        for path in [empty, fieldless, loose_steps, loose_bullets] {
            let error =
                resolve_plan_file(root, json!({"from_file": path.clone()}), false).unwrap_err();
            assert!(error.contains(&path), "the refusal names {path}: {error}");
        }
    }

    #[test]
    fn a_bold_step_header_is_not_wrapped_twice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = write_plan_file(
            root,
            "bold.md",
            "## Steps\n### **Already bold**\nBody.\n### Header only\n",
        );
        let resolved = resolve_plan_file(root, json!({"from_file": path}), false).unwrap();
        assert_eq!(
            resolved["steps"],
            json!(["**Already bold** Body.", "**Header only**"])
        );
    }

    #[test]
    fn drafts_older_than_seven_days_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let id = save_draft(root, &json!({"title": "Held"}), None).unwrap();
        let folder = drafts_dir(root);
        let path = folder.join(format!("{id}.json"));
        assert!(path.is_file());

        // A sweep at "now" keeps a fresh draft.
        prune_with(&folder, SystemTime::now());
        assert!(
            path.is_file(),
            "a fresh draft survives its own save's prune"
        );

        // Eight days later the same sweep removes it.
        prune_with(
            &folder,
            SystemTime::now() + DRAFT_TTL + Duration::from_secs(1),
        );
        assert!(!path.is_file(), "an expired draft is pruned");
    }
}
