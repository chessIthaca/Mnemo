// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The four routing labels a step's tier is recorded under — the labels the
//! kNN hint over `dispatch_routing.jsonl` votes with — plus the strike
//! counters the worker pump and the turn loop share (plan 2ba2168a, design
//! §4.3; plan d834ee41 removed the classifier that used to answer a question
//! over them).
//!
//! The four labels are:
//!
//! - [`LABEL_TRIVIAL`] — a mechanical edit;
//! - [`LABEL_ROUTINE`] — specified implementation work;
//! - [`LABEL_INVOLVED`] — a normal multi-file change with a clear spec;
//! - [`LABEL_HARD`] — work with a subtle failure mode, a shared contract or a
//!   design decision the spec leaves open.
//!
//! The labels are deliberately neutral English — never model-quality
//! adjectives, and never the harder tier ids they map onto (`medium` /
//! `high`; see [`tier_for_label`]) — because they are on-disk wire values in
//! the routing log: renaming one means migrating that log.
//!
//! # Ladder order
//!
//! [`LABEL_LADDER`] is the one place label order lives: [`label_above`] walks
//! it to escalate to the next offered label, and [`label_for_tier`] maps a
//! recorded tier back to its label.
//!
//! # Strikes
//!
//! [`call_signature`] is the canonical fingerprint of one tool call (name +
//! arguments, with JSON key order and the provider's call ids ignored) and
//! [`Strikes`] counts consecutive failed or repeated calls, firing exactly
//! once per streak when the count reaches its limit — the "this session looks
//! stuck" nudge. Both live here so Mnemo2's worker pump and the kernel's turn
//! loop share one definition.

use std::collections::BTreeMap;

use crate::tool::ToolResult;

use super::dispatch::EDIT_GATE_MARK;
use crate::tool::agent::read_registry::UNKNOWN_RECEIPT_MARK;

/// The label for a small, local, mechanical change.
pub const LABEL_TRIVIAL: &str = "trivial";

/// The label for specified implementation work that follows an existing
/// pattern.
pub const LABEL_ROUTINE: &str = "routine";

/// The label for a normal multi-file change with a clear spec — the
/// `medium` tier's work (design §3.1).
pub const LABEL_INVOLVED: &str = "involved";

/// The label for work with a subtle failure mode, a shared contract or an
/// open design decision.
pub const LABEL_HARD: &str = "hard";

/// The four labels in ascending difficulty order.
const LABEL_LADDER: [&str; 4] = [LABEL_TRIVIAL, LABEL_ROUTINE, LABEL_INVOLVED, LABEL_HARD];

/// Which of the four labels have somewhere to route to.
///
/// A label is offered only when its target resolves to a live endpoint. All
/// four are offered whenever routing runs on the tier ladder: an empty tier
/// folds down to the tier below it at run time (design §3.2), so its label
/// still has somewhere to route to. [`is_offered`] is the accessor every
/// ladder walk goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfferedLabels {
    /// [`LABEL_TRIVIAL`] has a target.
    pub trivial: bool,
    /// [`LABEL_ROUTINE`] has a target.
    pub routine: bool,
    /// [`LABEL_INVOLVED`] has a target.
    pub involved: bool,
    /// [`LABEL_HARD`] has a target.
    pub hard: bool,
}

impl OfferedLabels {
    /// How many labels have somewhere to route to.
    pub fn count(self) -> usize {
        usize::from(self.trivial)
            + usize::from(self.routine)
            + usize::from(self.involved)
            + usize::from(self.hard)
    }
}

/// Whether `label` is one of the four labels and is offered.
fn is_offered(label: &str, offered: OfferedLabels) -> bool {
    if label == LABEL_TRIVIAL {
        offered.trivial
    } else if label == LABEL_ROUTINE {
        offered.routine
    } else if label == LABEL_INVOLVED {
        offered.involved
    } else if label == LABEL_HARD {
        offered.hard
    } else {
        false
    }
}

/// Where `label` sits on the ladder (0 `trivial`, 1 `routine`, 2 `involved`,
/// 3 `hard`), or `None` for a label the ladder does not know.
fn ladder_rank(label: &str) -> Option<usize> {
    LABEL_LADDER.iter().position(|candidate| *candidate == label)
}

/// The label one level harder, if offered (`trivial` → `routine` →
/// `involved` → `hard`), skipping un-offered labels. `None` for
/// [`LABEL_HARD`], an unknown label, or when nothing harder is offered.
pub fn label_above(label: &str, offered: OfferedLabels) -> Option<&'static str> {
    let rank = ladder_rank(label)?;
    LABEL_LADDER
        .into_iter()
        .skip(rank + 1)
        .find(|candidate| is_offered(candidate, offered))
}

/// The tier id a routing label maps to (design §3.1): `trivial` → `trivial`,
/// `routine` → `routine`, `involved` → `medium`, `hard` → `high`. `None` for
/// anything else — `escalate` has no label (it is never a first pick, so
/// no routing surface is ever offered it) and unknown strings do not
/// route. This is the ONLY label↔tier mapping in the codebase (interface
/// contract, 2026-11-04): consumers map through it, never around it.
pub fn tier_for_label(label: &str) -> Option<&'static str> {
    if label == LABEL_TRIVIAL {
        Some("trivial")
    } else if label == LABEL_ROUTINE {
        Some("routine")
    } else if label == LABEL_INVOLVED {
        Some("medium")
    } else if label == LABEL_HARD {
        Some("high")
    } else {
        None
    }
}

/// The routing label for a tier id — the inverse of [`tier_for_label`]:
/// `trivial` → `trivial`, `routine` → `routine`, `medium` → `involved`,
/// `high` → `hard`. `None` for `escalate` (never offered to either routing
/// surface) and for unknown ids.
pub fn label_for_tier(tier_id: &str) -> Option<&'static str> {
    if tier_id == "trivial" {
        Some(LABEL_TRIVIAL)
    } else if tier_id == "routine" {
        Some(LABEL_ROUTINE)
    } else if tier_id == "medium" {
        Some(LABEL_INVOLVED)
    } else if tier_id == "high" {
        Some(LABEL_HARD)
    } else {
        None
    }
}

/// Canonical tool-call signature for strike counting: `{name, args}` with
/// every object's keys sorted (recursively) and any `id` / `tool_use_id` /
/// `call_id` key dropped, so a provider's call ids and JSON key order cannot
/// make two identical calls look different.
pub fn call_signature(name: &str, args: &serde_json::Value) -> String {
    format!("{name} {}", canonical_value(args))
}

/// The provider's per-call id keys, dropped from every object so a call id
/// never makes two otherwise-identical calls look different.
const CALL_ID_KEYS: [&str; 3] = ["id", "tool_use_id", "call_id"];

/// Rebuild `value` with every object's keys sorted and [`CALL_ID_KEYS`]
/// dropped, recursively (arrays keep their order).
fn canonical_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .iter()
                .filter(|(key, _)| !CALL_ID_KEYS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), canonical_value(value)))
                .collect();
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonical_value).collect())
        }
        other => other.clone(),
    }
}

/// Is this failed tool result a STEERING redirect — the harness pointed the
/// model at the next step instead of failing work it did wrong?
///
/// Two results are steering: the stale-read gate's interception
/// ([`EDIT_GATE_MARK`]) and the registry's unknown receipt
/// ([`UNKNOWN_RECEIPT_MARK`]). Both are followed by exactly one correct move
/// (re-read the file, then retry), so counting them as strikes pushes a worker
/// that is doing the right thing toward the "looks stuck" nudge. They count as
/// neither a failure nor a success (plan 5b85ab61 step 4); the other receipt
/// errors — a cite naming another path, a cite outside the read's range — are
/// real mistakes and stay strikes.
///
/// A successful result is never a redirect, whatever its output says.
pub fn is_steering_redirect(result: &ToolResult) -> bool {
    if result.success {
        return false;
    }
    result.output.contains(EDIT_GATE_MARK) || result.output.contains(UNKNOWN_RECEIPT_MARK)
}

/// Consecutive failed-or-repeated tool calls: the strike counter behind the
/// one-shot "this session looks stuck" nudge.
///
/// A strike is a tool call that failed, or that repeats the previous call's
/// [`call_signature`]; any successful non-repeated call ends the streak.
/// [`observe`](Self::observe) returns `true` exactly once per streak, on the
/// call that brings the count to `limit` — never again on the ones after it
/// until the streak ends (or [`reset`](Self::reset) is called).
#[derive(Debug, Clone)]
pub struct Strikes {
    count: u32,
    last: Option<String>,
    limit: u32,
}

impl Strikes {
    /// A counter that fires on the `limit`-th consecutive strike.
    pub fn new(limit: u32) -> Self {
        Self { count: 0, last: None, limit }
    }

    /// Observe one tool call: its [`call_signature`] and whether it failed.
    /// Returns `true` exactly once per streak, on the call that brings the
    /// count to the limit.
    pub fn observe(&mut self, signature: String, failed: bool) -> bool {
        let repeated = self.last.as_deref() == Some(signature.as_str());
        if failed || repeated {
            self.count += 1;
        } else {
            self.count = 0;
        }
        self.last = Some(signature);
        self.count == self.limit
    }

    /// Observe a STEERING call — one the harness redirected rather than
    /// failed (see [`is_steering_redirect`]): it is neither a strike nor a
    /// success, so the count is left exactly as it was.
    ///
    /// An exact repeat of the previous call's signature is still a strike
    /// (the model re-emitting the same call verbatim is stuck whatever the
    /// last result said), and only that branch can fire. `last` becomes this
    /// signature either way, so the next call is compared against it.
    pub fn observe_neutral(&mut self, signature: String) -> bool {
        let repeated = self.last.as_deref() == Some(signature.as_str());
        self.last = Some(signature);
        if !repeated {
            // No add and no reset: a redirect must not push the session
            // toward the nudge, and must not wipe a streak that is real.
            return false;
        }
        self.count += 1;
        self.count == self.limit
    }

    /// Start over: the streak and the previous call are both forgotten, so
    /// the next call is never a repeat of a pre-reset one.
    pub fn reset(&mut self) {
        self.count = 0;
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn all_offered() -> OfferedLabels {
        OfferedLabels { trivial: true, routine: true, involved: true, hard: true }
    }

    #[test]
    fn ladder_order_is_trivial_to_hard() {
        // The ladder is the one place label order lives: `label_above` walks
        // it to find the next rung up, so its order must stay trivial → hard.
        assert_eq!(LABEL_LADDER, [LABEL_TRIVIAL, LABEL_ROUTINE, LABEL_INVOLVED, LABEL_HARD]);
        let all = all_offered();
        let mut walked = vec![LABEL_TRIVIAL];
        let mut current = LABEL_TRIVIAL;
        while let Some(next) = label_above(current, all) {
            walked.push(next);
            current = next;
        }
        assert_eq!(walked, LABEL_LADDER.to_vec());
        assert_eq!(ladder_rank(LABEL_TRIVIAL), Some(0));
        assert_eq!(ladder_rank(LABEL_HARD), Some(3));
        assert_eq!(ladder_rank("unknown"), None);
    }

    #[test]
    fn label_above_skips_unoffered_labels() {
        let all = all_offered();
        assert_eq!(label_above(LABEL_TRIVIAL, all), Some(LABEL_ROUTINE));
        assert_eq!(label_above(LABEL_ROUTINE, all), Some(LABEL_INVOLVED));
        assert_eq!(label_above(LABEL_INVOLVED, all), Some(LABEL_HARD));
        assert_eq!(label_above(LABEL_HARD, all), None);

        let no_involved = OfferedLabels {
            trivial: true,
            routine: true,
            involved: false,
            hard: true,
        };
        assert_eq!(label_above(LABEL_ROUTINE, no_involved), Some(LABEL_HARD));
        assert_eq!(label_above(LABEL_INVOLVED, no_involved), Some(LABEL_HARD));

        let only_trivial =
            OfferedLabels { trivial: true, routine: false, involved: false, hard: false };
        assert_eq!(label_above(LABEL_TRIVIAL, only_trivial), None);
        assert_eq!(label_above("unknown", all), None);
    }

    #[test]
    fn labels_and_tier_ids_map_both_ways() {
        // The four labels map to their four pickable tiers (interface
        // contract, 2026-11-04) and back, round-trip total.
        for (label, tier) in [
            (LABEL_TRIVIAL, "trivial"),
            (LABEL_ROUTINE, "routine"),
            (LABEL_INVOLVED, "medium"),
            (LABEL_HARD, "high"),
        ] {
            assert_eq!(tier_for_label(label), Some(tier));
            assert_eq!(label_for_tier(tier), Some(label));
        }
        // `escalate` has no label in either direction: it is never a first
        // pick, so no routing surface is ever offered it.
        assert_eq!(label_for_tier("escalate"), None);
        assert_eq!(tier_for_label("escalate"), None);
        // Legacy ids and unknown strings do not map.
        for stray in ["simple", "average", "difficult", "custom", ""] {
            assert_eq!(tier_for_label(stray), None);
            assert_eq!(label_for_tier(stray), None);
        }
    }

    #[test]
    fn call_signature_ignores_ids_and_key_order() {
        let one = json!({
            "command": "cargo test",
            "id": "call-1",
            "options": {"b": 2, "a": 1, "tool_use_id": "call-1"},
        });
        let other = json!({
            "options": {"a": 1, "b": 2, "call_id": "call-9"},
            "command": "cargo test",
        });
        assert_eq!(call_signature("run_shell", &one), call_signature("run_shell", &other));
        // The name and the real arguments still tell calls apart.
        assert_ne!(call_signature("run_shell", &one), call_signature("read_files", &one));
        assert_ne!(
            call_signature("run_shell", &one),
            call_signature("run_shell", &json!({"command": "cargo build"}))
        );
    }

    #[test]
    fn strikes_fire_once_at_three_failures() {
        let mut strikes = Strikes::new(3);
        assert!(!strikes.observe("call-a".into(), true));
        assert!(!strikes.observe("call-a".into(), true));
        assert!(strikes.observe("call-a".into(), true), "the third consecutive failure fires");
        assert!(!strikes.observe("call-a".into(), true), "fires once per streak, not every call");
        assert!(!strikes.observe("call-a".into(), true));
    }

    #[test]
    fn identical_calls_count_as_strikes() {
        let mut strikes = Strikes::new(3);
        // The first call has no predecessor to repeat; each identical call
        // after it is one strike.
        assert!(!strikes.observe("same".into(), false));
        assert!(!strikes.observe("same".into(), false));
        assert!(!strikes.observe("same".into(), false));
        assert!(strikes.observe("same".into(), false), "the third repeat fires");
    }

    #[test]
    fn a_new_successful_call_resets() {
        let mut strikes = Strikes::new(3);
        assert!(!strikes.observe("call-a".into(), true));
        assert!(!strikes.observe("call-a".into(), true));
        // A different call that succeeded ends the streak.
        assert!(!strikes.observe("call-b".into(), false));
        assert!(!strikes.observe("call-a".into(), true));
        assert!(!strikes.observe("call-a".into(), true));
        assert!(strikes.observe("call-a".into(), true), "a fresh streak fires at three again");
    }

    #[test]
    fn reset_forgets_the_streak_and_the_previous_call() {
        let mut strikes = Strikes::new(3);
        assert!(!strikes.observe("call-a".into(), true));
        assert!(!strikes.observe("call-a".into(), true));
        strikes.reset();
        // After a reset the next call is not a repeat of the pre-reset one,
        // and the streak starts from zero.
        assert!(!strikes.observe("call-a".into(), false));
        assert!(!strikes.observe("call-a".into(), false));
        assert!(!strikes.observe("call-a".into(), false));
        assert!(strikes.observe("call-a".into(), false));
    }

    #[test]
    fn neutral_calls_neither_strike_nor_reset() {
        // fail, neutral, fail: the redirect in the middle is invisible to the
        // counter — it neither adds nor wipes what the real failure started.
        let mut strikes = Strikes::new(3);
        assert!(!strikes.observe("call-a".into(), true));
        assert!(!strikes.observe_neutral("call-b".into()), "a neutral call never fires");
        assert!(!strikes.observe("call-c".into(), true));
        assert_eq!(strikes.count, 2, "the neutral call neither added nor reset a strike");

        // fail, fail, neutral, fail: the last real failure is the third.
        let mut strikes = Strikes::new(3);
        assert!(!strikes.observe("call-a".into(), true));
        assert!(!strikes.observe("call-b".into(), true));
        assert!(!strikes.observe_neutral("call-c".into()));
        assert!(strikes.observe("call-d".into(), true), "the streak survives the neutral call");

        // A neutral call after the streak already fired does not fire again.
        assert!(!strikes.observe_neutral("call-e".into()));
        assert_eq!(strikes.count, 3);
    }

    #[test]
    fn neutral_repeat_still_strikes() {
        // The same signature sent again is a strike even when the harness
        // answered it with a redirect: the model is stuck on one call.
        let mut strikes = Strikes::new(2);
        assert!(!strikes.observe_neutral("same".into()));
        assert_eq!(strikes.count, 0, "the first call has no predecessor to repeat");
        assert!(!strikes.observe_neutral("same".into()));
        assert_eq!(strikes.count, 1);
        assert!(strikes.observe_neutral("same".into()), "the repeated redirects fire at the limit");
    }

    #[test]
    fn steering_redirects_are_the_two_gate_markers_on_a_failure() {
        assert!(is_steering_redirect(&ToolResult::error(format!(
            "{EDIT_GATE_MARK}: your last 1 file_edit attempts failed because the old_string \
             did not match"
        ))));
        assert!(is_steering_redirect(&ToolResult::error(format!(
            "{UNKNOWN_RECEIPT_MARK} 'r7' — it is not in the registry"
        ))));
        // A real receipt mistake stays a strike (plan 5b85ab61 step 4).
        assert!(!is_steering_redirect(&ToolResult::error(
            "read receipt 'r7' belongs to src/a.rs, not src/b.rs"
        )));
        // A success that merely mentions the marker is not a redirect.
        assert!(!is_steering_redirect(&ToolResult::success(format!(
            "read 3 lines; the next {EDIT_GATE_MARK} note tells you what to do"
        ))));
    }
}
