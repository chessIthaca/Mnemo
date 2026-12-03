**6b: Final sweep of stale Laya comments and log text**

Intent: after the removal, no comment, doc comment or log line describes a Laya classifier as if it still ran. This step changes comments, doc comments, log strings and one test name only. It makes no behaviour change.

Common:
- Find text with Mnemo's search / search_read first. Use `git grep -n -i laya` for the final exact check. Mnemo's search skips src-tauri/src/mnemo2/team/tests.rs, so use git grep for that file.
- `#![deny(warnings)]` applies. Never run `cargo fmt --all`.
- Vocabulary: the kept feature is "the routing hint" or "the kNN hint over past finished steps". The learnings bundle is "routing learnings". The retired classifier, when a removal note needs to name it, is "the retired Laya classifier".

Edits (find each by its text; line numbers are approximate):
1. src/agent/route_knn.rs:
   - The module doc at ~7, ~24 and ~62 still describes a "served backend", "Laya's" answer and "Laya always" as the fallback. Rewrite these so the kNN vote is the only answerer. With no vote, no hint is given and dispatch uses the lead's tier or the fallback tier.
   - Rename the test `embedder_failure_falls_back_to_laya` to `embedder_failure_gives_no_hint`. Keep its body; adjust only the comments in it.
2. src/host/models_host.rs:13: drop the comparison "like the shared `laya-serve`". Describe the models host on its own terms. Comment only.
3. src/host/embed_download.rs:434: replace "(the laya pipeline's rule)" with a neutral reason, or drop it.
4. src/config/endpoints.rs:48 and :139: "Laya's fixed question never incorporates it" becomes "the routing hint never reads it". "The four rungs Laya and the kNN may pick" becomes "The four rungs the routing hint may pick".
5. src/agent/prompt.rs:1152: reword the comment so it does not suggest Laya still exists. For example: "memory_write keeps the writer's title verbatim (auto-typing was removed)".
6. src-tauri/src/mnemo2/ipc.rs: in the doc comments and the three eprintln! messages around the learnings check (~69, ~101, ~794, ~814, ~832, ~838, ~849, ~871), "Laya's learnings" / "Laya learning rows" / "Laya learnings" become "routing learnings" / "routing learning rows". Do NOT rename any function, event name, command or type, and do not touch the `.coding/laya` path strings.
7. src-tauri/src/mnemo2/mod.rs:76: "Laya's dispatch routing decisions travelling with..." becomes "The routing hint's dispatch decisions travelling with...".
8. src-tauri/src/mnemo2/team/merge.rs: in the eprintln at ~649, "the Laya learnings" becomes "the routing learnings". The comment at ~844 changes "Laya routing" to "routing".
9. src-tauri/src/mnemo2/team/control.rs:1223: "not by Laya" becomes "not by the routing hint".
10. src-tauri/src/mnemo2/route_labels.rs:9: reword "the Laya model never ..." to describe the kNN hint learning from the log.
11. src-tauri/src/mnemo2/phase3.rs:611: "Laya's dispatch routing learnings bundle" becomes "the routing learnings bundle". Keep the `.coding/laya/` path literal.
12. Any other comment you find with `git grep -n -i laya -- src src-tauri/src src-tauri/mnemo2-app/src mnemo2/src` that describes Laya as live. Reword it the same way.

Leave these as they are; they are justified:
- data paths (`~/.mnemo/laya/training`, `.coding/laya`, `laya/` dirs in watchers)
- laya_learnings / laya_cleanup module and file names
- serde aliases and old-row fixtures (`laya_tier`, `routed_by: "laya"`, `source: "laya"`)
- tests that assert something is absent (`*_no_laya_*`)
- notes that say "since the Laya removal"
- the `laya-hosted` reserved key
- the `LayaLearningsSheet` / `layaLearnings` identifiers
- CHANGELOG/PLAN history

Done checklist:
- `cargo build --workspace --all-targets`
- `cargo test --workspace --no-fail-fast`
- `cargo clippy --workspace --all-targets`
- `npm test --workspace mnemo2` and `npm run check --workspace mnemo2`, if you touched mnemo2/src
- The commit message lists every remaining `git grep -il laya -- src src-tauri mnemo2/src` file with a one-line reason.

Don't touch: behaviour, identifiers (except the one test rename), data paths, .coding/, CHANGELOG.md, PLAN.md.
