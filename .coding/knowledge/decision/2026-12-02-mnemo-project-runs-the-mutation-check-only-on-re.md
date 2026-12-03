+++
title = "Mnemo project runs the mutation check only on request (`[mutation] auto = false`)"
created = "2026-12-02"
evidence = "proof.rs MutationCfg.auto; proving.rs mutation_due; tests load_proof_config_reads_mutation_auto, mutation_auto_false_skips_the_automatic_run, mutation_check_tool_runs_when_auto_is_false."
+++

On 2026-12-02 the user decided the automatic mutation check was not worth its cost. Each high-risk tip cost about 1–1.5 hours of CPU, it ran again on every new tip, and it found only a few real test gaps. `.coding/checks.toml` `[mutation]` now sets `auto = false`, so Mnemo never runs cargo-mutants after a worker's turn. The lead runs `team_mutation_check` only for critical changes. The post-merge sweep (`sweep` key) also stays off. The `auto` key defaults to true, so other projects keep the automatic run. Killing an `--in-place` cargo-mutants run leaves a mutant in the source; the command uses copy mode.
