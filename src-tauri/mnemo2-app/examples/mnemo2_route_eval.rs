// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

#![deny(warnings)]

//! `mnemo2_route_eval` — the routing eval's CLI (plan 2ba2168a, design §4.8).
//!
//! Asks a RUNNING Laya about the hand set — and, with `--history` /
//! `--first-prompt`, the mined corpora — one prompt at a time, under four
//! labels and again under three and two, then prints the threshold sweep, the
//! misses and the suggested gates.
//! The last run's suggestions land in `<training_dir>/route_eval.json`, which
//! the Laya page shows beside its gates.
//!
//! `--proven` runs the honest measurement instead (plan d4d7605c): the hand set
//! and the mined corpora carry no proven tier, so it scores Laya and the kNN
//! overlay on the dispatch log's REAL proven tiers only, querying every case
//! leave-one-out, and sweeps the overlay's `min_share` so a data import can be
//! measured before and after. It replaces the ad-hoc join script the
//! 2026-12-01 baseline was hand-computed with.
//!
//! `--json` prints the same numbers as JSON instead of the human tables.
//!
//! `--laya-url` names the classifier to score. Without it, the tool uses the
//! hosted Jev-compatible classifier saved in Settings (`[general.laya]
//! hosted_url` plus the `laya-hosted` key in keys.toml) and prints only its
//! URL; with no hosted classifier saved the flag is required, since the managed
//! sidecar binds a dynamically chosen loopback port and persists nothing, so a
//! separate process cannot discover it. `--api-key-env TYPESAFE_API_KEY` adds a bearer key for a hosted Jev
//! endpoint (TypeSafe's Jev serves the same `/v1/systemone` shape as
//! `laya-serve`, but wants an `Authorization` header), read from the named
//! environment variable — the key itself never reaches a command line, the
//! report or a log.
//!
//! Run with `cargo run -p mnemo2-app --example mnemo2_route_eval --
//! --laya-url http://127.0.0.1:PORT`.

use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use mnemo::config::{self, Config};
use mnemo::memory::classifier::{ClassifierStatus, LayaClassifier};
use mnemo::memory::EmbedderStatus;
use mnemo::provider::client_factory::build_embedder;
use mnemo::EmbedderGetter;
use mnemo::OfferedLabels;
use mnemo::RouteKnn;

use mnemo_app::mnemo2::dispatch_routing::{self, DispatchRoutingRow};
use mnemo_app::mnemo2::route_eval::{self, EvalCase};

/// The tool's usage line and the flag explanations.
const USAGE: &str = "usage: mnemo2_route_eval [--laya-url URL] [--history] [--first-prompt | --proven]
         [--api-key-env NAME] [--model NAME] [--json]
\
\n\
  --laya-url URL   the running Laya's base URL (default: the hosted classifier\n\
                   saved in Settings, with its saved key; required otherwise,\n\
                   as the managed sidecar binds a dynamic loopback port)\n\
  --model NAME     the `model` field sent to the classifier (default: the
\n                   hosted model saved in Settings, jev-latest; none with
\n                   an explicit --laya-url)
\n  --history        also classify step texts mined from .coding/plans/*.md and\n\
                   .coding/reviews/team-*.md plus the dispatch log's labelled\n\
                   outcomes\n\
  --first-prompt   classify plain-language first-prompt twins of the hand set\n\
  --proven         score Laya and the kNN overlay on the dispatch log's real\n\
                   proven tiers only, each case excluded from its own vote,\n\
                   and sweep the overlay's min_share (exclusive with\n\
                   --history and --first-prompt)\n\
  --json           print the report as JSON instead of the tables\n\
  --api-key-env NAME\n\
                   read a bearer API key for a hosted Jev-compatible endpoint\n\
                   (e.g. TypeSafe's Jev) from the environment variable NAME;\n\
                   the key is never passed on the command line or printed;\n\
                   it overrides a key saved in Settings\n\
  -h, --help       show this text";

/// The parsed command line.
struct Flags {
    /// The running Laya's base URL.
    laya_url: Option<String>,
    /// The `model` name to send, if any.
    model: Option<String>,
    /// Mine the history corpus and the dispatch log's outcome cases.
    history: bool,
    /// Twin the hand set into first-prompt form.
    first_prompt: bool,
    /// Score only the dispatch log's real proven tiers, leave-one-out.
    proven: bool,
    /// Print the report as JSON instead of the human tables.
    json: bool,
    /// The NAME of the environment variable holding a bearer API key.
    api_key_env: Option<String>,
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

/// Parse the flags; an unknown flag or a missing value is an error carrying
/// the usage text.
fn parse_flags(args: impl Iterator<Item = String>) -> Result<Flags, String> {
    let mut flags = Flags {
        laya_url: None,
        model: None,
        history: false,
        first_prompt: false,
        proven: false,
        json: false,
        api_key_env: None,
        help: false,
    };
    let mut args = args.peekable();
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--laya-url" => {
                let url = args.next().ok_or_else(|| format!("--laya-url needs a URL\n{USAGE}"))?;
                flags.laya_url = Some(url);
            }
            "--model" => {
                let name = args.next().ok_or_else(|| {
                    format!(
                        "--model needs a name
{USAGE}"
                    )
                })?;
                flags.model = Some(name);
            }
            "--api-key-env" => {
                let name = args
                    .next()
                    .ok_or_else(|| format!("--api-key-env needs a variable name\n{USAGE}"))?;
                flags.api_key_env = Some(name);
            }
            "--history" => flags.history = true,
            "--first-prompt" => flags.first_prompt = true,
            "--proven" => flags.proven = true,
            "--json" => flags.json = true,
            "-h" | "--help" => flags.help = true,
            other => return Err(format!("unknown flag '{other}'\n{USAGE}")),
        }
    }
    Ok(flags)
}

/// Resolve the bearer key `--api-key-env` names.
///
/// The flag carries the VARIABLE's name, never the key: the key is read from
/// the environment, which keeps it out of the process's argument list and out
/// of any shell history. `None` (no flag) means no `Authorization` header, as
/// before. An unset or empty variable is an error naming the variable — the
/// message never carries the value, and there is deliberately no flag that
/// would take the key itself.
fn api_key_from_env(name: Option<&str>) -> Result<Option<String>, String> {
    let Some(name) = name else {
        return Ok(None);
    };
    let key = match std::env::var(name) {
        Ok(key) => key,
        Err(std::env::VarError::NotPresent) => {
            return Err(format!(
                "--api-key-env: the environment variable {name} is not set"
            ))
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!(
                "--api-key-env: the environment variable {name} does not hold valid UTF-8"
            ))
        }
    };
    if key.trim().is_empty() {
        return Err(format!(
            "--api-key-env: the environment variable {name} is empty"
        ));
    }
    Ok(Some(key))
}

/// The classifier to score and its bearer key: an explicit `--laya-url` wins
/// (with the `--api-key-env` key, if any); otherwise the hosted Jev-compatible
/// classifier saved in Settings under `config_dir` (`[general.laya]` enabled
/// with a `hosted_url`) and its `laya-hosted` key from keys.toml, which
/// `--api-key-env` still overrides. No flag and no hosted classifier is an
/// error. No error ever carries the key: a config that will not load is
/// reported without the loader's text, which could quote keys.toml.
fn resolve_classifier_target(
    flags: &Flags,
    config_dir: &Path,
) -> Result<(String, Option<String>, Option<String>), String> {
    let env_key = api_key_from_env(flags.api_key_env.as_deref())?;
    if let Some(url) = &flags.laya_url {
        return Ok((url.clone(), env_key, flags.model.clone()));
    }
    let config = Config::load(config_dir).map_err(|_| {
        format!(
            "cannot read the Settings in {} to find a hosted classifier \
             (config.toml or keys.toml does not parse); pass --laya-url",
            config_dir.display()
        )
    })?;
    let Some(url) = config.general.general.laya.hosted_target() else {
        return Err(format!(
            "--laya-url is required unless Settings has a hosted classifier\n{USAGE}"
        ));
    };
    let key = env_key.or_else(|| {
        config
            .keys
            .get(config::keys::LAYA_HOSTED_KEY)
            .map(str::to_string)
    });
    let model = flags.model.clone().or_else(|| {
        Some(
            config
                .general
                .general
                .laya
                .hosted_model_or_default()
                .to_string(),
        )
    });
    Ok((url.to_string(), key, model))
}

/// Assemble the corpus the flags ask for: the hand set, optionally twinned and
/// optionally extended with the mined history and the log's labelled
/// outcomes.
fn corpus(flags: &Flags) -> Result<Vec<EvalCase>, String> {
    let hand_set = route_eval::parse_hand_set(route_eval::HAND_SET_JSONL)?;
    let hand_set = if flags.first_prompt {
        route_eval::first_prompt_twins(&hand_set)
    } else {
        hand_set
    };
    let mut cases = hand_set;
    if flags.history {
        let plans = read_markdown_dir(Path::new(".coding/plans"), false)?;
        let reviews = read_markdown_dir(Path::new(".coding/reviews"), true)?;
        cases.extend(route_eval::history_corpus(&plans, &reviews));
        cases.extend(route_eval::outcome_cases(&read_log_rows()));
    }
    Ok(cases)
}

/// Every `.md` document in `dir` (only `team-*.md` when `team_only`), in
/// filesystem order.
fn read_markdown_dir(dir: &Path, team_only: bool) -> Result<Vec<String>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
    let mut docs = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("cannot read {}: {error}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".md") || (team_only && !name.starts_with("team-")) {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(entry.path()) {
            docs.push(text);
        }
    }
    Ok(docs)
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

/// The first line of a case's text, capped so the miss list stays readable.
fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= 100 {
        return line.to_string();
    }
    let mut capped: String = line.chars().take(97).collect();
    capped.push_str("...");
    capped
}

/// Print one offered-label count's sweep, its suggestion and its misses.
fn print_report(report: &route_eval::EvalReport, cases: usize) {
    println!(
        "\n{} labels offered — {} cases, default gate {:.3}",
        report.labels, cases, report.default_gate
    );
    println!("{:>6}  {:>7}  {:>8}", "gate", "routed", "accuracy");
    for row in &report.table {
        println!(
            "{:>6.3}  {:>6.1}%  {:>7.1}%",
            row.threshold,
            row.routed_share * 100.0,
            row.accuracy * 100.0
        );
    }
    match report.suggested {
        Some(gate) => println!("suggested min_confidence_{} = {gate:.3}", report.labels),
        None => println!(
            "no gate keeps {:.0}% accuracy on the routed cases — the provisional default stands",
            90.0
        ),
    }
    println!("misses at the default gate: {}", report.misses.len());
    for miss in &report.misses {
        let expected = miss.expected.as_deref().unwrap_or("no route");
        let got = match (&miss.got, miss.confidence) {
            (Some(label), Some(confidence)) => format!("{label} ({confidence:.2})"),
            (Some(label), None) => label.clone(),
            (None, _) => "no answer".to_string(),
        };
        println!("  want {expected:<8} got {got:<16} {}", first_line(&miss.text));
    }
}

/// Build the classifier for `url`, run the three label-count passes (four,
/// three and two offered) and write the record.
async fn run() -> Result<(), String> {
    let flags = parse_flags(std::env::args().skip(1))?;
    if flags.help {
        println!("{USAGE}");
        return Ok(());
    }
    if flags.proven && (flags.history || flags.first_prompt) {
        return Err(format!(
            "--proven cannot be combined with --history or --first-prompt\n{USAGE}"
        ));
    }
    let (url, api_key, model) =
        resolve_classifier_target(&flags, &config::resolve_config_dir(None))?;
    if flags.laya_url.is_none() {
        // stderr, so a `--json` report on stdout stays pure JSON. The URL only:
        // the key never reaches the output.
        eprintln!(
            "using the hosted classifier at {url}, model {} (key from Settings)",
            model.as_deref().unwrap_or("none")
        );
    }
    if flags.proven {
        return run_proven(&url, flags.json, api_key, model).await;
    }
    let cases = corpus(&flags)?;
    if cases.is_empty() {
        return Err("the corpus is empty".to_string());
    }
    println!("classifying {} prompts, one at a time, against {url}", cases.len());

    let status = Arc::new(RwLock::new(ClassifierStatus::default()));
    let classifier = LayaClassifier::with_timeout(&url, status, Duration::from_secs(30))
        .map_err(|error| format!("cannot build the Laya client for {url}: {error}"))?
        .with_api_key(api_key)
        .with_model(model);

    let four_offered = OfferedLabels {
        trivial: true,
        routine: true,
        involved: true,
        hard: true,
    };
    let three_offered = OfferedLabels {
        trivial: true,
        routine: true,
        involved: false,
        hard: true,
    };
    let two_offered = OfferedLabels { trivial: true, routine: false, involved: false, hard: true };
    let mut reports = Vec::new();
    for offered in [four_offered, three_offered, two_offered] {
        let scores = route_eval::classify_corpus(&classifier, offered, &cases).await;
        reports.push(route_eval::report(&scores, offered));
        if !flags.json {
            print_report(reports.last().expect("just pushed"), cases.len());
        }
    }

    let record = route_eval::eval_record(&reports[0], &reports[1], &reports[2]);
    route_eval::save_eval_record(&record)?;
    if flags.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&reports).map_err(|error| error.to_string())?
        );
    } else {
        println!("\nwrote {}", route_eval::route_eval_path().display());
    }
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

/// Print the proven-tier report: the cases per tier, Laya's exact/within-one
/// and its answer histogram, the overlay's leave-one-out coverage/exact sweep,
/// the combined policy at the shipped share and how much of the overlay's
/// evidence is imported rather than real.
fn print_proven(report: &route_eval::ProvenReport, model_id: &str, min_rows: usize) {
    println!(
        "\nproven tiers: {} cases ({} skipped for an empty text), real labels only",
        report.cases, report.skipped
    );
    println!("{:<10} {:>6}", "tier", "cases");
    for (tier, count) in &report.by_expected {
        println!("{tier:<10} {count:>6}");
    }
    println!();
    print_tier_score("Laya (every answer)", &report.laya, report.cases);
    print_tier_score("Laya (at its default gate)", &report.laya_gated, report.cases);
    println!("Laya's answers:");
    for (tier, count) in &report.laya_answer_histogram {
        let share = if report.cases == 0 {
            0.0
        } else {
            *count as f64 / report.cases as f64
        };
        println!("  {tier:<8} {count:>4}  {}", percent(share));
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
        "\ncombined at the shipped min_share {:.2}:",
        dispatch_routing::RoutingSettings::default().knn_min_share
    );
    print_tier_score(
        "combined policy",
        &report.combined_at_default_share,
        report.cases,
    );
    println!(
        "imported neighbours: {} of the overlay's votes",
        percent(report.knn_imported_vote_share)
    );
}

/// The honest measurement (plan d4d7605c): the dispatch log's real proven
/// tiers only, Laya and the kNN overlay scored on them with each case
/// excluded from its own vote. The overlay is built with the app's configured
/// embedder over the real routing log, so its vectors are the ones dispatch
/// computes. `api_key` is the hosted endpoint's bearer key, if the flag asked
/// for one.
async fn run_proven(
    url: &str,
    json: bool,
    api_key: Option<String>,
    model: Option<String>,
) -> Result<(), String> {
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
    let classifier_status = Arc::new(RwLock::new(ClassifierStatus::default()));
    let offered = OfferedLabels {
        trivial: true,
        routine: true,
        involved: true,
        hard: true,
    };
    let classifier = LayaClassifier::with_timeout(url, classifier_status, Duration::from_secs(30))
        .map_err(|error| format!("cannot build the Laya client for {url}: {error}"))?
        .with_api_key(api_key)
        .with_model(model);
    if !json {
        println!(
            "scoring {} proven cases, one at a time, against {url}",
            cases.len()
        );
    }
    let report =
        route_eval::evaluate_proven(&cases, &classifier, &knn, offered, settings.knn_min_rows)
            .await;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?
        );
        return Ok(());
    }
    print_proven(&report, &model_id, settings.knn_min_rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(laya_url: Option<&str>, api_key_env: Option<&str>) -> Flags {
        Flags {
            laya_url: laya_url.map(str::to_string),
            model: None,
            history: false,
            first_prompt: false,
            proven: true,
            json: false,
            api_key_env: api_key_env.map(str::to_string),
            help: false,
        }
    }

    #[test]
    fn route_eval_defaults_to_hosted_settings() {
        let dir = tempfile::tempdir().expect("config dir");
        // No hosted classifier saved: the flag is required.
        let err = resolve_classifier_target(&flags(None, None), dir.path())
            .expect_err("nothing to score");
        assert!(
            err.contains("--laya-url is required unless Settings has a hosted classifier"),
            "{err}"
        );

        std::fs::write(
            dir.path().join("config.toml"),
            "[general.laya]\nenabled = true\nhosted_url = \"https://jev.example.com/\"\n",
        )
        .expect("config.toml");
        let mut keys = config::KeyStore::default();
        keys.insert(config::keys::LAYA_HOSTED_KEY.to_string(), "k-saved".to_string());
        keys.save(&dir.path().join("keys.toml")).expect("keys.toml");

        assert_eq!(
            resolve_classifier_target(&flags(None, None), dir.path()),
            Ok((
                "https://jev.example.com".to_string(),
                Some("k-saved".to_string()),
                Some("jev-latest".to_string())
            ))
        );
        // An explicit --laya-url still wins, without the saved key.
        assert_eq!(
            resolve_classifier_target(&flags(Some("http://127.0.0.1:9"), None), dir.path()),
            Ok(("http://127.0.0.1:9".to_string(), None, None))
        );
        // --api-key-env overrides the saved key.
        let var = "MNEMO2_ROUTE_EVAL_TEST_KEY_D8810C85";
        std::env::set_var(var, "k-env");
        assert_eq!(
            resolve_classifier_target(&flags(None, Some(var)), dir.path()),
            Ok((
                "https://jev.example.com".to_string(),
                Some("k-env".to_string()),
                Some("jev-latest".to_string())
            ))
        );
        std::env::remove_var(var);

        // Disabled = no hosted classifier.
        std::fs::write(
            dir.path().join("config.toml"),
            "[general.laya]\nhosted_url = \"https://jev.example.com\"\n",
        )
        .expect("config.toml");
        assert!(resolve_classifier_target(&flags(None, None), dir.path()).is_err());
    }
}
