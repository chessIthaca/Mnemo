+++
title = "governed_files — one owner per file, plus one anchor per capability"
created = "2026-12-03"
evidence = "The config.yaml comments on each block. governed_files_exist_in_the_repo in tests/integration/openspec.rs keeps every entry real."
+++

In .coding/openspec/config.yaml, a capability governs only files no other spec governs. The exception is one anchor file: the file that implements the capability's central requirement, governed even when another spec governs it too, so that the spec gate fires for the code the spec describes. The config comment names each anchor. Examples are merge-gate→team/merge.rs, review-findings→team/review.rs, worker-lifecycle→team/record.rs and agent-workers→team/agent_watch.rs. Cross-reference instead of governing twice. src/project/git_ops.rs stays ungoverned on purpose, because the team merge goes through the git seam. A known leftover: dispatch-routing, external-lead, tier-ladder and worker-brief all govern the same ~13 team/*.rs files, so narrowing them is a separate cleanup. Never cite record dates of 2027-01-11 in specs; that is a bulk-import stamp from a wrong clock.
