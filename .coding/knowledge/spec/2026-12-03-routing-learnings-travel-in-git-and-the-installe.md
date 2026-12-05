+++
title = "Routing learnings travel in git and the installer, with a question when a copy conflicts"
supersedes = "2026-11-08-laya-s-routing-decisions-travel-in-git-and-the-i"
created = "2026-12-03"
evidence = "src-tauri/src/mnemo2/laya_learnings.rs; LayaLearningsSheet.test.ts."
+++

What Mnemo2 learns for tier choice is the decision log `~/.mnemo/laya/training/dispatch_routing.jsonl`, which the kNN routing hint (src/agent/route_knn.rs) votes over. No classifier model exists any more. A project with a `.coding/laya/` folder carries its rows in git (`.coding/laya/dispatch_routing.jsonl`, with a union merge rule in .gitattributes). The installer ships a bundle as a Tauri resource. src-tauri/src/mnemo2/laya_learnings.rs imports and exports these, and asks the user through the learnings sheet (LayaLearningsSheet.svelte, titled as routing learnings) when a copy conflicts. The import record is `learnings_imports.json`. The paths keep "laya" on purpose: there is no migration.
