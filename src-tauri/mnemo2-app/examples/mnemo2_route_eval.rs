// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

#![deny(warnings)]

//! `mnemo2_route_eval` — the routing hint's honest measurement (plans
//! d4d7605c, d834ee41): on the dispatch log's REAL proven tiers only, it
//! scores the kNN overlay leave-one-out (each case excluded from its own vote,
//! swept over `min_share`) and the lead's own recorded tier. The overlay uses
//! the app's configured embedder over the real routing log, so its vectors
//! are the ones dispatch computes. Nothing is written.
//!
//! `--proven` is the only mode and is accepted for old command lines;
//! `--json` prints the report as JSON.
//!
//! Run with `cargo run -p mnemo2-app --example mnemo2_route_eval -- --proven`.

use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use mnemo::config::{self, Config};
use mnemo::memory::EmbedderStatus;
use mnemo::provider::client_factory::build_embedder;
use mnemo::EmbedderGetter;
use mnemo::OfferedLabels;
use mnemo::RouteKnn;

use mnemo_app::mnemo2::dispatch_routing::{self, DispatchRoutingRow};
use mnemo_app::mnemo2::route_eval;

const USAGE: &str = "usage: mnemo2_route_eval [--proven] [--json]\n\n\
  --proven     score the kNN routing hint (leave-one-out) and the lead's own\n\
               tier on the dispatch log's proven tiers (the only mode)\n\
  --json       print the report as JSON instead of the tables\n\
  -h, --help   show this text";

/// The parsed command line.
#[derive(Debug)]
struct Flags {
    /// Print the report as JSON instead of the human tables.
    json: bool,
    /// Show the usage text and stop.
    help: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mnemo2_route_eval: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Parse the flags; an unknown flag — including the removed classifier flags —
/// is an error carrying the usage text.
fn parse_flags(args: impl Iterator<Item = String>) -> Result<Flags, String> {
    let mut flags = Flags { json: false, help: false };
    for argument in args {
        match argument.as_str() {
            "--proven" => {}
            "--json" => flags.json = true,
            "-h" | "--help" => flags.help = true,
            other => return Err(format!("unknown flag '{other}'\n{USAGE}")),
        }
    }
    Ok(flags)
}

/// The dispatch log's rows; a missing log is no rows and a torn line is
/// skipped (the log is append-only).
fn read_log_rows() -> Vec<DispatchRoutingRow> {
    let Ok(text) = std::fs::read_to_string(dispatch_routing::dispatch_routing_log_path()) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Score the kNN routing hint and the lead's own tier on the dispatch log's
/// proven tiers: every case is one leave-one-out query over the real log with
/// the app's configured embedder, so the vectors are the ones dispatch
/// computes. Nothing is written and no classifier is contacted.
async fn run() -> Result<(), String> {
    let flags = parse_flags(std::env::args().skip(1))?;
    if flags.help {
        println!("{USAGE}");
        return Ok(());
    }
    let cases = route_eval::proven_cases(&read_log_rows());
    if cases.is_empty() {
        return Err(
            "the routing log proves no tier yet — no worker carries a real outcome label"
                .to_string(),
        );
    }
    let config_dir = config::resolve_config_dir(None);
    let config = Config::load(&config_dir).map_err(|error| error.to_string())?;
    let status = Arc::new(RwLock::new(EmbedderStatus::default()));
    let embedder = build_embedder(
        &config,
        &config::embedder_cache_dir(&config_dir),
        Arc::clone(&status),
    );
    if let Some(model) = &config.general.general.bundled_embedding_model {
        if embedder.model_id() != model {
            return Err(format!(
                "the configured embedder '{model}' did not load (active: '{}'); the overlay's \
                 vectors would not be the ones dispatch writes — fix the model install first",
                embedder.model_id()
            ));
        }
    }
    let model_id = embedder.model_id().to_string();
    let getter: EmbedderGetter = Arc::new(move || Arc::clone(&embedder));
    let knn = RouteKnn::new(getter, dispatch_routing::dispatch_routing_log_path());
    let settings = dispatch_routing::load_routing_settings(&config_dir);
    let offered = OfferedLabels {
        trivial: true,
        routine: true,
        involved: true,
        hard: true,
    };
    if !flags.json {
        println!("scoring {} proven cases", cases.len());
    }
    let report = route_eval::evaluate_proven(&cases, &knn, offered, settings.knn_min_rows).await;
    if flags.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?
        );
        return Ok(());
    }
    print_proven(&report, &model_id, settings.knn_min_rows);
    Ok(())
}

/// Format a share as a percentage.
fn percent(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

/// One policy's line: how much of the corpus it answered, then its exact and
/// within-one shares of those answers.
fn print_tier_score(label: &str, score: &route_eval::TierScore, cases: usize) {
    let coverage = if cases == 0 {
        0.0
    } else {
        score.answered as f64 / cases as f64
    };
    println!(
        "{label:<24} answered {:>4} ({:>6})   exact {:>6}   within one {:>6}",
        score.answered,
        percent(coverage),
        percent(score.exact),
        percent(score.within_one),
    );
}

/// Print the proven-tier report: the cases per tier, the kNN hint's
/// leave-one-out coverage/exact sweep, its score at the shipped `min_share`,
/// the lead's own tier, and how much of the overlay's evidence is imported
/// rather than real.
fn print_proven(report: &route_eval::ProvenReport, model_id: &str, min_rows: usize) {
    println!(
        "\nproven tiers: {} cases ({} skipped for an empty text), real labels only",
        report.cases, report.skipped
    );
    println!("{:<10} {:>6}", "tier", "cases");
    for (tier, count) in &report.by_expected {
        println!("{tier:<10} {count:>6}");
    }
    println!(
        "\nkNN leave-one-out (embedder '{model_id}', floor of {min_rows} real labels):"
    );
    println!(
        "{:>6}  {:>8}  {:>8}  {:>6}",
        "share", "answered", "coverage", "exact"
    );
    for row in &report.knn_sweep {
        let coverage = if report.cases == 0 {
            0.0
        } else {
            row.answered as f64 / report.cases as f64
        };
        let exact = if row.answered == 0 {
            0.0
        } else {
            row.correct as f64 / row.answered as f64
        };
        println!(
            "{:>6.2}  {:>8}  {:>8}  {:>6}",
            row.min_share,
            row.answered,
            percent(coverage),
            percent(exact)
        );
    }
    println!(
        "\nkNN at the shipped min_share {:.2}:",
        dispatch_routing::RoutingSettings::default().knn_min_share
    );
    print_tier_score("kNN routing hint", &report.knn_at_default_share, report.cases);
    print_tier_score("lead's own tier", &report.lead, report.cases);
    println!(
        "imported neighbours: {} of the overlay's votes",
        percent(report.knn_imported_vote_share)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_flags_takes_proven_json_and_help() {
        let flags = parse_flags(vec!["--proven".to_string(), "--json".to_string()].into_iter())
            .expect("both flags parse");
        assert!(flags.json);
        assert!(!flags.help);

        let flags = parse_flags(vec!["-h".to_string()].into_iter()).expect("-h parses");
        assert!(flags.help);
        assert!(!flags.json);

        parse_flags(Vec::<String>::new().into_iter()).expect("no flags is the default run");
    }

    #[test]
    fn parse_flags_rejects_the_removed_classifier_flags() {
        for flag in ["--laya-url", "--api-key-env", "--model", "--history", "--first-prompt"] {
            let error = parse_flags(vec![flag.to_string()].into_iter())
                .expect_err(&format!("{flag} must not parse"));
            assert!(error.contains("unknown flag"), "{flag}: {error}");
        }
    }
}
