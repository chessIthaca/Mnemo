// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

#![deny(warnings)]

//! `mnemo2_route_labels` — the routing-label CLI (plan d4d7605c, step 3).
//!
//! Three commands, all over the machine-wide routing log
//! (`dispatch_routing_log_path()`):
//!
//! - `export` writes the step texts that carry no real label as one JSON object
//!   per line (`Candidate`: `case_id`, `text`, `source_ref`), so a strong model
//!   can judge them a batch at a time.
//! - `import` validates a judged or synthetic label file into `label_import`
//!   rows. Without `--write` it prints the per-tier counts and every rejected
//!   line and writes nothing.
//! - `stats` prints the real and imported labels per tier — the corpus the kNN
//!   overlay votes over.
//!
//! The judging itself is not done here: a Claude Code agent reads the exported
//! file, adds a `tier` to each line and hands it back to `import`.
//!
//! Run with `cargo run -p mnemo2-app --example mnemo2_route_labels -- <command>`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use mnemo_app::mnemo2::dispatch_routing;
use mnemo_app::mnemo2::route_labels::{self, Origin};

/// The tool's usage text and its three commands.
const USAGE: &str = "usage: mnemo2_route_labels <command> [flags]\n\
\n\
  export --out FILE [--limit N] [--project DIR]\n\
                   write the unlabelled step texts, one JSON object per line\n\
                   (default cap 2000; DIR defaults to the current directory\n\
                   and its .coding/plans/*.md are mined too)\n\
  import --origin judged|synthetic --judge NAME FILE [--write]\n\
                   validate a label file: without --write print the per-tier\n\
                   counts and the rejected lines and write nothing\n\
  stats            print the real and imported labels per tier";

/// The parsed command line.
struct Flags {
    /// The subcommand.
    command: String,
    /// `export`: the file to write.
    out: Option<PathBuf>,
    /// `export`: how many candidates to write (defaults to the cap).
    limit: Option<usize>,
    /// `export`: the project whose plans are mined (defaults to the cwd).
    project: Option<PathBuf>,
    /// `import`: where the labels came from.
    origin: Option<Origin>,
    /// `import`: the model or agent that produced them.
    judge: Option<String>,
    /// `import`: the label file to read.
    file: Option<PathBuf>,
    /// `import`: append the rows instead of only reporting them.
    write: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mnemo2_route_labels: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Parse the flags of `command`; an unknown flag or a missing value is an
/// error carrying the usage text.
fn parse_flags(command: &str, args: impl Iterator<Item = String>) -> Result<Flags, String> {
    let mut flags = Flags {
        command: command.to_string(),
        out: None,
        limit: None,
        project: None,
        origin: None,
        judge: None,
        file: None,
        write: false,
    };
    let mut args = args.peekable();
    while let Some(argument) = args.next() {
        match (command, argument.as_str()) {
            ("export", "--out") => {
                let value = args.next().ok_or_else(|| format!("--out needs a file\n{USAGE}"))?;
                flags.out = Some(PathBuf::from(value));
            }
            ("export", "--limit") => {
                let value = args.next().ok_or_else(|| format!("--limit needs a number\n{USAGE}"))?;
                let limit = value
                    .parse()
                    .map_err(|_| format!("--limit needs a number, got '{value}'\n{USAGE}"))?;
                flags.limit = Some(limit);
            }
            ("export", "--project") => {
                let value =
                    args.next().ok_or_else(|| format!("--project needs a directory\n{USAGE}"))?;
                flags.project = Some(PathBuf::from(value));
            }
            ("import", "--origin") => {
                let value = args.next().ok_or_else(|| format!("--origin needs a value\n{USAGE}"))?;
                let origin = Origin::parse(&value)
                    .ok_or_else(|| format!("--origin must be judged or synthetic\n{USAGE}"))?;
                flags.origin = Some(origin);
            }
            ("import", "--judge") => {
                let value = args.next().ok_or_else(|| format!("--judge needs a name\n{USAGE}"))?;
                flags.judge = Some(value);
            }
            ("import", "--write") => flags.write = true,
            (_, other) if !other.starts_with("--") && flags.file.is_none() => {
                flags.file = Some(PathBuf::from(other));
            }
            (_, other) => return Err(format!("unknown flag '{other}'\n{USAGE}")),
        }
    }
    Ok(flags)
}

/// Dispatch on the subcommand.
fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or_else(|| format!("missing command\n{USAGE}"))?;
    let flags = parse_flags(&command, args)?;
    match flags.command.as_str() {
        "export" => export(&flags),
        "import" => import(&flags),
        "stats" => stats(&flags),
        other => Err(format!("unknown command '{other}'\n{USAGE}")),
    }
}

/// `export`: write the unlabelled step texts as candidate lines.
fn export(flags: &Flags) -> Result<(), String> {
    let out = flags
        .out
        .clone()
        .ok_or_else(|| format!("--out is required\n{USAGE}"))?;
    let log = dispatch_routing::dispatch_routing_log_path();
    let rows = route_labels::load_rows(&log);
    let plans = plan_markdowns(flags.project.as_deref().unwrap_or(Path::new(".")))?;
    // The full list first: the printed total must be the truth, not the cap.
    let picked = route_labels::candidates(&rows, &plans, None);
    let total = picked.len();
    let cap = flags.limit.unwrap_or(route_labels::CANDIDATE_CAP);
    let written = total.min(cap);
    let mut body = String::new();
    for candidate in picked.iter().take(written) {
        let line = serde_json::to_string(candidate)
            .map_err(|error| format!("cannot encode a candidate: {error}"))?;
        body.push_str(&line);
        body.push('\n');
    }
    std::fs::write(&out, body).map_err(|error| format!("cannot write {}: {error}", out.display()))?;
    println!(
        "wrote {written} candidates to {} (of {total} unlabelled step texts)",
        out.display()
    );
    if written < total {
        println!("raise --limit to export the remaining {} texts", total - written);
    }
    Ok(())
}

/// `import`: validate a label file and, with `--write`, append its rows.
fn import(flags: &Flags) -> Result<(), String> {
    let origin = flags
        .origin
        .ok_or_else(|| format!("--origin is required\n{USAGE}"))?;
    let judge = flags
        .judge
        .as_deref()
        .ok_or_else(|| format!("--judge is required\n{USAGE}"))?;
    let file = flags
        .file
        .clone()
        .ok_or_else(|| format!("a label file is required\n{USAGE}"))?;
    let text = std::fs::read_to_string(&file)
        .map_err(|error| format!("cannot read {}: {error}", file.display()))?;
    let log = dispatch_routing::dispatch_routing_log_path();
    let rows = route_labels::load_rows(&log);
    let plan =
        route_labels::validate_imports(&text, origin, judge, &rows, now_millis());

    println!("{}: {} rows ready", file.display(), plan.rows.len());
    for (tier, count) in &plan.per_tier {
        println!("  {tier:<8} {count}");
    }
    println!("rejected {} lines", plan.rejected.len());
    for (line, reason) in &plan.rejected {
        println!("  line {line}: {reason}");
    }
    if !flags.write {
        println!("nothing written (pass --write to append to {})", log.display());
        return Ok(());
    }
    let verified = route_labels::append_imports(&log, &plan.rows)?;
    println!(
        "appended {verified} of {} rows to {}",
        plan.rows.len(),
        log.display()
    );
    if verified != plan.rows.len() {
        return Err(format!(
            "only {verified} of {} rows reached {}",
            plan.rows.len(),
            log.display()
        ));
    }
    Ok(())
}

/// `stats`: print the real and imported labels per tier.
fn stats(flags: &Flags) -> Result<(), String> {
    if flags.file.is_some() {
        return Err(format!("stats takes no arguments\n{USAGE}"));
    }
    let log = dispatch_routing::dispatch_routing_log_path();
    let rows = route_labels::load_rows(&log);
    let counts = route_labels::label_stats(&rows);
    println!("log: {}", log.display());
    print_tiers("real", &counts.real);
    print_tiers("imported", &counts.imported);
    Ok(())
}

/// Print one label kind's per-tier counts, cheapest tier first.
fn print_tiers(kind: &str, counts: &BTreeMap<String, usize>) {
    let total: usize = counts.values().sum();
    let cells: Vec<String> = route_labels::TIERS
        .iter()
        .map(|tier| format!("{tier} {}", counts.get(*tier).copied().unwrap_or(0)))
        .collect();
    println!("{kind:<8} {} (total {total})", cells.join(", "));
}

/// Every `.md` plan document under `<project>/.coding/plans`, as
/// (`plan_id` = file stem, document). A missing folder is no plans.
fn plan_markdowns(project: &Path) -> Result<Vec<(String, String)>, String> {
    let dir = project.join(".coding").join("plans");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", dir.display())),
    };
    let mut plans = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(plan_id) = name.strip_suffix(".md") else {
            continue;
        };
        let markdown = std::fs::read_to_string(entry.path())
            .map_err(|error| format!("cannot read {}: {error}", entry.path().display()))?;
        plans.push((plan_id.to_string(), markdown));
    }
    plans.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(plans)
}

/// Unix milliseconds, the timestamp an imported row carries.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}
