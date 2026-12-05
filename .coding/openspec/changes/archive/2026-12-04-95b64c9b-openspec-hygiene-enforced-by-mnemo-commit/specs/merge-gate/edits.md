# merge-gate: sections edited by plan 95b64c9b

## Purpose
the Purpose names the spec gates: declared spec edits and the spec-impact reason

What must be true before a worker's branch joins the lead's local working branch, and what the merge itself does: the gates read at the merge-time tip, including the spec gates (spec files change only through a plan's declared spec changes, and a plan that declared no spec impact needs a written spec_impact_reason when its diff shows specified behaviour), the merge of the exact reviewed commit with a merge commit, the branch and checkout cleanup a clean merge performs, the conflict halt, the records a merge writes and a revert keeps, and the merge train that checks several reviewed workers in one run. A merge halts on conflict and never touches `main`. `external-lead` owns the integrate path that brings a branch into a worker; `regression-proof` owns the proof that the regression test is red at the merged tip; `review-findings` owns how the review and its findings are written down; `check-runs` owns how a check run is scheduled and executed; `agent-workers` owns the worktree pool and its placement that a merge releases.
