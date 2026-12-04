// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Spec hygiene reported in one place (plan 95b64c9b, decisions D4, D9, D10).
//!
//! Four kinds of debt are invisible in a normal tool answer: a source file no
//! capability owns, a spec merge left uncommitted, a close-time drift finding
//! still open, and a closed plan whose touched files belong to a capability
//! whose spec never recorded it. Each was a real failure in FactoryGame. This
//! module holds the report those four make, its one-line summary for
//! `team_status`, and the long form with the exact remedy per section.

use super::ownership::OwnershipReport;

/// Every kind of OpenSpec hygiene debt a project can carry, as computed now.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct HygieneReport {
    /// The ownership lint: unowned and multi-owned files, capabilities that
    /// own no file, and governed-files entries that name nothing.
    pub ownership: OwnershipReport,
    /// Repo-relative files under `.coding/openspec` that are not committed —
    /// a close that wrote its merge and never committed it looks exactly like
    /// this. Empty without a git seam.
    pub uncommitted_spec_files: Vec<String>,
    /// (plan id, finding id, excerpt) for every open close-time drift finding
    /// on an open plan.
    pub open_drift: Vec<(String, String, String)>,
    /// (plan id, plan title, capability, files) for every closed plan whose
    /// step files are owned by a capability whose spec never names the plan.
    /// A plan that declared no spec impact is listed too, its title marked.
    pub needs_backfill: Vec<(String, String, String, Vec<String>)>,
}

impl HygieneReport {
    /// One line for `team_status`, listing only the counts that are non-zero,
    /// or `None` when there is no debt at all.
    ///
    /// Example: `unowned 3 · uncommitted spec files 1 · open drift findings 2`.
    pub fn summary_line(&self) -> Option<String> {
        let mut parts = Vec::new();
        let unowned = self.ownership.unowned.len();
        if unowned > 0 {
            parts.push(format!("unowned {unowned}"));
        }
        let uncommitted = self.uncommitted_spec_files.len();
        if uncommitted > 0 {
            parts.push(format!("uncommitted spec files {uncommitted}"));
        }
        let drift = self.open_drift.len();
        if drift > 0 {
            parts.push(format!("open drift findings {drift}"));
        }
        let backfill = self.needs_backfill.len();
        if backfill > 0 {
            parts.push(format!("plans needing backfill {backfill}"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }

    /// True when the report has nothing to report.
    pub fn is_clean(&self) -> bool {
        self.ownership.is_clean()
            && self.uncommitted_spec_files.is_empty()
            && self.open_drift.is_empty()
            && self.needs_backfill.is_empty()
    }

    /// The full report, one section per kind of debt, each naming the tool or
    /// config change that clears it, or one line saying everything is clean.
    pub fn render(&self) -> String {
        if self.is_clean() {
            return "Spec hygiene is clean: every source file has an owner, no spec file is \
                    uncommitted, no drift finding is open and no closed plan owes a backfill."
                .to_string();
        }
        let mut out = String::from("Spec hygiene\n");
        if !self.ownership.is_clean() {
            out.push_str(
                "\nOwnership (fix .coding/openspec/config.yaml — governed_files or ungoverned):\n",
            );
            out.push_str(&self.ownership.render());
            out.push('\n');
        }
        if !self.uncommitted_spec_files.is_empty() {
            out.push_str(&format!(
                "\nUncommitted spec files ({}) — commit them; a spec merge must never be left \
                 in the checkout:\n",
                self.uncommitted_spec_files.len()
            ));
            for path in &self.uncommitted_spec_files {
                out.push_str(&format!("- {path}\n"));
            }
        }
        if !self.open_drift.is_empty() {
            out.push_str(&format!(
                "\nOpen drift findings ({}) — resolve each with plan_spec_finding status=fixed \
                 (after a plan_update spec_edits removes the text) or status=waived with a reason:\n",
                self.open_drift.len()
            ));
            for (plan_id, finding_id, excerpt) in &self.open_drift {
                out.push_str(&format!(
                    "- plan {plan_id} finding {finding_id}: \"{excerpt}\"\n"
                ));
            }
        }
        if !self.needs_backfill.is_empty() {
            out.push_str(&format!(
                "\nPlans needing a backfill ({}) — record their spec change with plan_backfill_spec:\n",
                self.needs_backfill.len()
            ));
            for (plan_id, title, capability, files) in &self.needs_backfill {
                let files = if files.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", files.join(", "))
                };
                out.push_str(&format!(
                    "- plan {plan_id} \"{title}\": capability {capability}{files}\n"
                ));
            }
        }
        out
    }
}
