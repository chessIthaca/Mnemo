+++
title = "Laya classifier foundation — opt-in Classifier trait + Laya backend + status + Settings — MERGED into main (f7e1fa5)"
supersedes = "2027-01-11-laya-classifier-foundation-opt-in-classifier-tra-3"
created = "2027-01-11"
status = "superseded"
+++

MERGED into main at f7e1fa5 (f7e1fa5d052c93068097a8078bf6e326ad935ce2) on 2026-09-26 via PR #7 (merge_to_main skill, PR path); branch wt/mnemo deleted both remotely (by the human) and locally (post-merge closeout step 3); pre-merge tip 2203439. Subject of this record: Laya classifier foundation — opt-in Classifier trait + Laya backend + status + Settings — its landed work was already in main via PR #6 (merge 614c42f); PR #7 carried the branch's remaining work plus the bookkeeping records. Nothing is pending on this record.

Amended 2027-01-11: The `endpoint: Option<String>` config field, the `laya_enabled`/`laya_endpoint` patch keys and the config-driven `build_classifier` described above were REMOVED by plan 2f74e10a (2027-02, wt/mnemo): Laya is managed-only — the app owns the runtime and the only client builder is `build_managed_classifier(port, status)` — and English-only. A config.toml still carrying `endpoint`/`mode`/`checkpoint` loads fine (no deny_unknown_fields) and the keys drop on the next save; pinned by `config::general::tests::laya_removed_mode_endpoint_and_checkpoint_keys_are_ignored`. The foundation's other invariants (opt-in default, absent section ⇒ nothing exists, statuses over `classifier://status`) are unchanged.
