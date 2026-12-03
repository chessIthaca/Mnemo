+++
title = "measure Mnemo's tier routing against proven tiers, not mnemo2_route_eval's history mode"
created = "2026-12-02"
evidence = "route_eval run with --laya-url on 2026-12-01 (10,060 of ~10,800 listed misses were 'want no route'); join script over dispatch_routing.jsonl in this session"
+++

mnemo2_route_eval --history scores ~10k mined plan steps whose expected answer is "no route" (they have no known tier), so its accuracy (2-6%) is meaningless for tier quality. Measure instead from ~/.mnemo/laya/training/dispatch_routing.jsonl: join each worker's `route` row (Laya/kNN answer, `source` laya|knn, knn_label/knn_share) with its proven tier (the `outcome` row's `label`, or the last lead/user reroute `to_tier`), mapping legacy/Laya labels simple->trivial, average->routine, involved->medium, hard/difficult->high. Baseline 2026-12-01 (393 steps): Laya base model exact 27% (39% above its gate) and it answers "medium" for 83% of steps; the kNN overlay exact 60% on the 68 steps it answered. More labelled rows mainly help through the kNN overlay.

Amended 2026-12-02: `mnemo2_route_eval --proven` replaces the hand-written join script this baseline was computed with (plan d4d7605c step 2): it scores Laya and the kNN overlay on the dispatch log's real proven tiers only, queries every case leave-one-out (`classify_excluding` on the case's own text sha), sweeps `knn_min_share` over 0.50–0.80 and prints the cases per tier, Laya's exact/within-one/gated figures and answer histogram, the overlay's coverage/exact sweep, the combined policy at the shipped default share and the share of imported neighbours; `--json` prints the same as a `ProvenReport`.

Amended 2026-12-02 (first import experiment, `--proven` on 510 real proven tiers):

| run | Laya exact | kNN @0.50 coverage/exact | kNN @0.80 coverage/exact | combined @0.80 exact |
|---|---|---|---|---|
| baseline (real labels only) | 27.3% (says medium for 99.4%) | 67.5% / 51.2% | 22.2% / 65.5% | 37.4% (93.9% answered) |
| + 1,000 Opus-judged plan steps | unchanged | 80.6% / 46.7% | 17.1% / 60.9% | n/a (Laya was down during that run) |
| + 160 synthetic (100 trivial, 60 high) only | unchanged | 66.9% / 51.0% | 21.6% / 65.5% | 37.2% |

Neither import helped, so both were removed from the routing log. The rule is to remove an import by origin when exact accuracy drops at the shipped share. Judged labels made up half of the neighbours' votes and lowered exact at every share. A strong model's reading of a step's difficulty does not match the proven tier (the tier the work actually merged at), so they act as noise against the real labels. Synthetic specs barely land near real step texts (1.8% of votes), so they change almost nothing. The label files and the judge brief are kept in `.coding/laya/labels/` for later experiments. Re-import with `mnemo2_route_labels import --origin judged --judge claude-opus-5-5 FILE --write`; remove imports by filtering `"event":"label_import"` rows. Practical notes: Laya's port changes when Mnemo restarts (find the listening port of the laya-serve python process and check `/health`); back up `~/.mnemo/laya/training/dispatch_routing.jsonl` before an import; the running Mnemo's in-memory kNN index fully reflects a removal only after a restart.

Amended 2026-12-02: Hosted Jev (TypeSafe, model jev-latest, 515 proven cases: high 125, medium 138, routine 195, trivial 57): 40.8% exact and 85.2% within one, vs the local Laya base model's 27.3% exact. Jev's answers are spread out (medium 59.6%, high 20.4%, routine 15.1%, trivial 4.9%), where local Laya said medium 99.4% of the time. Always answering "routine" scores 37.9% exact, so Jev is only about 3 points above that. Combined with kNN at min_share 0.80: 48.0% exact, vs 37.4% with local Laya. kNN alone at 0.80 covers 21.9% at 65.5% exact; at 0.50–0.60 it covers 67.8% at 50.4% exact. Run it with `mnemo2_route_eval --proven`, which uses the hosted URL, key and model saved in Settings.
