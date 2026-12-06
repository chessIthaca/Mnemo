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

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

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
