# Pool build caches: measurements and recommendation

Plan `f8088ffd` (Mnemo effectiveness), step 6 — research only, no product code changes.

- **Date:** 2026-11-28, measurements 03:51–04:04 local time.
- **Machine:** Windows 11, 16 cores / 32 threads, 123.6 GB RAM. The project lives on `D:`
  (299.9 GB).
- **Load:** a full Mnemo check run (`cargo test --workspace --no-fail-fast`, started 03:41:27,
  PIDs 115296/77068) was active during **every** timing below; the machine was not quiet. All
  wall-clock numbers are on a loaded machine and are **relative**, not absolute.
- **Method:** the existing pool and lead-target caches were only **read** (sizes, file names,
  hashes). Every build ran in this worker's own checkout `D:\Mnemo\.worktrees\pool-6`, which had
  **no `target/`** at dispatch, into a throwaway `--target-dir` **inside that pool's own
  `target/`**. No pool cache and no lead `target/` was deleted, moved or written; `CARGO_TARGET_DIR`
  was never set. The probe directories were deleted afterwards (D: had 11.2 GB free afterwards,
  2.4–5.2 GB while a probe was building).

## 1. Where the disk goes

`target/` of each checkout, measured 03:52–03:56 (GB; file counts where they matter):

| checkout | total | debug/deps | debug/incremental | debug/build | debug/examples | release | llvm-cov-target | leftover `.tmp*` | rest¹ |
|---|---|---|---|---|---|---|---|---|---|
| lead `D:\Mnemo` | 43.03 | 12.17 (3,497) | 23.13 (18,926) | 1.05 | 0.54 | 4.49 | — | 0.77 | 0.88 |
| pool-1 | 45.65 | 11.17 (3,670) | 20.00 (17,025) | 0.88 | 0.54 | — | 10.67 | 1.09 | 1.30 |
| pool-2 | 38.67 | 12.29 (4,045) | 21.23 (17,547) | 0.93 | 0.54 | — | 2.15 | ~0 | 1.53 |
| pool-3 | 36.01 | 11.14 (4,322) | 21.13 (14,780) | 0.89 | 0.54 | — | — | 0.60 | 1.71 |
| pool-4 | 32.12 | 10.88 (3,638) | 18.41 | 0.93 | 0.54 | — | — | ~0 | 1.36 |
| pool-5 | 36.82 | 11.99 (4,049) | 22.14 | 0.98 | 0.54 | — | — | ~0 | 1.17 |
| **pools 1–5** | **189.27** | 57.47 | **102.91** | 4.61 | 2.70 | — | 12.82 | 1.69 | 7.07 |

pool-6 (this worker's checkout) had no `target/` at dispatch, so it is not in the table.

¹ "rest" = built binaries directly under `debug/`, `target/tmp` (`CARGO_TARGET_TMPDIR`),
`.fingerprint`, and assorted small dirs.

Findings:

- **Incremental compilation is 54% of all pool bytes** (102.91 GB of 189.27 GB) and 58–61% of each
  pool's `debug/` dir (18.41–23.13 GB per pool, 14,780–18,926 files).
- The parts that make a pool *warm* — `debug/deps` (third-party rlibs and the workspace's own
  test binaries), `debug/build` (build-script outputs) and `debug/examples` — are 64.8 GB across
  the five pools (34%).
- Two pools also hold `llvm-cov-target` (10.67 GB in pool-1, 2.15 GB in pool-2): coverage-build
  output from an earlier campaign, not a normal check artifact.
- Leftover `target/.tmp*` dirs from killed test processes (`.cargo/config.toml` sets `TMP`/`TEMP`
  to `target/`, so a killed test leaves its temp dir behind): 2,449 dirs / 1.09 GB in pool-1,
  one 0.60 GB dir in pool-3, 818 dirs / 0.77 GB in the lead checkout.
- The lead checkout is not a pool and is out of scope, but it carries the same 23.13 GB of
  incremental data.

## 2. Cold versus warm build

Command: `cargo test --workspace --no-run --target-dir target/cold-probe` (the build half of the
first check command, not the whole check run). Fresh empty dir → cold; immediate rerun → warm.

| probe | state | wall time | load (start → end) |
|---|---|---|---|
| cold | empty `target/cold-probe`; sccache installed and wired; incremental on | **243.1 s (4 min 03 s)** | 40% → 46% |
| warm | same dir, everything built | **4.3 s** (cargo fingerprint check, no compilation) | 71% → 55% |
| trim probe | same dir after deleting the 2.96 GB `debug/incremental` | **2.75 s**, no compilation | not measured (warm-run end: 55%) |

- The cold build's footprint was **10.17 GB**: `debug/deps` 5.19 GB (1,923 files),
  `debug/incremental` 2.96 GB, `debug/build` 0.68 GB, `debug/examples` 0.55 GB,
  `.fingerprint` 0.8 MB. A warm pool's 32–46 GB is the accumulation of repeated check runs
  (`cargo test` test-profile units, `cargo clippy --all-targets` metadata units, the `slow-e2e`
  feature variants, several branches) plus incremental sessions.
- **Deleting the incremental dir does not invalidate the target dir:** cargo still reported
  `Finished` in 2.75 s without compiling anything. Cargo's fingerprints do not depend on the
  incremental state, only on the compiled outputs.

## 3. Can another pool reuse a warm cache?

`debug/deps` artifacts are named `<crate>-<metadata>.rlib` / `.exe`; comparing the same relative
name and size across checkouts gives an **upper bound** on what a byte copy could carry over:

| checkout | deps | same name+size as another checkout | same name, different size | unique name |
|---|---|---|---|---|
| lead `D:\Mnemo` | 12.17 | 4.80 GB (1,994 files, 39%) | 4.89 GB (1,401) | 2.48 GB |
| pool-1 | 11.17 | 5.73 GB (3,559, 51%) | 4.49 GB (45) | 0.96 GB |
| pool-2 | 12.29 | 6.72 GB (3,980, 55%) | 5.56 GB (63) | 0.02 GB |
| pool-3 | 11.14 | 5.34 GB (3,571, 48%) | 4.55 GB (49) | 1.25 GB |
| pool-4 | 10.88 | 6.43 GB (3,589, 59%) | 4.42 GB (45) | 0.02 GB |
| pool-5 | 11.99 | 6.67 GB (3,951, 56%) | 5.01 GB (56) | 0.31 GB |

Byte identity is lower than the name+size match: in samples, 9 of 21 files of 200 KB–5 MB and
4 of 22 files of 1–40 MB were byte-identical, and 0 of 20 `debug/build` outputs were (each
differed by 12 bytes in ~300 KB — an embedded checkout path; the pool paths have equal length, so
the *sizes* match). So the "same name+size" 4.8–6.7 GB overstates what is really identical; the
rest of the differing bytes are the workspace's own crates (`.rlib`/`.pdb`/test `.exe`, ~50 large
files) plus embedded paths.

Practical answer:

- **Cargo cannot reuse another pool's target dir at all.** A target dir is tied to one checkout:
  fingerprints record the workspace's source paths/mtimes, and copying one between checkouts is
  unsupported and can produce stale builds. There is no in-place cross-pool reuse (0 GB).
- **`incremental/` is not shareable** either: it is per-crate dep-graph state for one checkout.
  The session directory *names* are largely the same across pools (127–173 of 134–181 per pool),
  but the content cannot be reused across checkouts. It is the 54% of pool disk that buys nothing
  across workers.
- **sccache is the only cross-pool mechanism, and it is already installed and wired:**
  `sccache` 0.19.0 at `C:\Users\carst\.cargo\bin\sccache.exe`, cache 18.73 GB on disk, **19 GiB of
  a 20 GiB cap (full)**, lifetime 788 compile requests / 572 executed / 391 hits / 177 misses
  (69% of executed). `src/host/sccache.rs::apply_env` puts `RUSTC_WRAPPER` on every
  Mnemo-spawned command (`run_command` in `src/tool/agent/shell.rs`, `src/agent/step_verify.rs`),
  so shell, jobs, check runs and proofs already share it.
- A/B measurement of sccache on fresh target dirs (`cargo test -p mnemo --lib --no-run`):

| probe | wrapper | wall time | load |
|---|---|---|---|
| A | sccache (`RUSTC_WRAPPER`) | **112.6 s** | 44% → 27% |
| B | pass-through rustc wrapper (no cache) | **140.6 s** | 39% → 29% |

  sccache made a fresh-target build of the `mnemo` lib ~28 s (~20%) faster. The pass-through
  wrapper adds a little per-invocation overhead, so the true benefit is ~15–20%. It does **not**
  shrink a pool's target dir — every pool still keeps its own deps/build/incremental — and its
  cache is already at its cap, so evictions limit how much history it can hold.

## 4. Options

Sizes from section 1, times from section 2/3. "Pool disk at rest" = the five pools now (189.27 GB).

### (a) A shared sccache for all pool checkouts

Already implemented (`src/host/sccache.rs`). Measured: ~20% faster fresh-target builds, 18.73 GB
cache at a full 20 GiB cap, 69% lifetime hit rate. **Disk effect on pools: none.** A cheap
follow-up would be to raise `SCCACHE_CACHE_SIZE` (e.g. 40 GiB) in `apply_env` so more
feature/profile variants stay cached; that trades pool disk for one shared cache.
Risk: none beyond cache size; it cannot replace the pools.

### (b) One shared `CARGO_TARGET_DIR`

Rejected. Cargo takes an **exclusive build lock on the target dir for the whole build**, so every
worker's (and the lead's) build would serialise machine-wide — the 20+ minute waits step 7 is
removing. Alternating checkouts would also recompile the workspace members and relink (their
fingerprints record the checkout's source paths), and the repo rule forbids setting
`CARGO_TARGET_DIR`. Its only real win — sharing the 57 GB of deps — is what sccache already gives
without the serialisation.

### (c) `CARGO_INCREMENTAL=0` for worker and check builds

Saves the measured **102.91 GB** (54% of pool bytes) and stops it regrowing. Risks/costs:
the flag is part of the build fingerprint, so switching it forces one recompile per pool; it
removes incremental reuse for a worker's repeated targeted builds (not measured, but it is the
only thing incremental is for); and it must be set on **every** spawned command (shell, jobs,
check runs, proofs) or the mixed flags thrash — one env hook next to `sccache::apply_env`, plus a
one-off deletion of the existing dirs. This changes compile behaviour on every build, the kind of
change that bit when caches were cleared before, for a saving (d) gets with none of that risk.

### (d) Trim the non-reusable part of a released pool's `target/` above a size cap

- **Disk effect (measured):** per pool, `debug/incremental` −18.41…−23.13 GB (mean −20.58),
  `llvm-cov-target` −0…−10.67 GB, leftover `.tmp*` −0…−1.09 GB. A released pool drops from
  32–46 GB to **~14–15 GB** (deps 10.9–12.3 + build 0.9–1.0 + examples 0.54 + rest ~1.2–1.7).
  The five pools now: **189.27 GB → ~72 GB** (about −117 GB).
- **Time effect (measured):** none for warm builds — the no-op rebuild is 4.3 s, and after
  deleting the 2.96 GB incremental dir the same tree still built in 2.75 s with **zero
  compilation**. The caches that make a pool warm (deps/build/examples) are kept. The next
  worker's changed crates recompile as they do today (its branch differs from the previous
  worker's anyway); it loses only the incremental session for those crates, which was never
  measured to be large.
- **Risks:** the delete must never race a new worker's build (rename the dir first — a fast
  metadata op — and delete the renamed dir on a detached thread, exactly the pattern
  `trim_pool_checkouts_impl` already uses for `trash-pool-*`); never trim a held pool; a trim
  failure must never fail the release (best effort, log like `trim_pool_checkouts` does).

### (e) Leave as is

189.27 GB in pools + 43.03 GB in the lead checkout on a 299.9 GB drive, 54% of the pool bytes
being unshareable incremental data. D: held ~11–13 GB free at rest and 2.4 GB while one cold probe
built; the next cold build, coverage run or extra pool can fill the drive. Rejected.

## 5. Recommendation: (d), trim a released pool's non-reusable caches

One change: **when a pool is released (and when an idle pool is trimmed), delete
`target/debug/incremental`, `target/llvm-cov-target` and leftover `target/.tmp*` if the pool's
`target/` exceeds a ~20 GB cap; keep everything else.**

Expected effect: −20.6 GB per released pool (measured range −18.4…−23.1 GB, plus stale
`llvm-cov-target`/`.tmp*`), the five pools now 189.27 GB → ~72 GB, no change to warm build time or
to any compile flag, and no check-run environment change.

### Code change

- `src/app/worktrees.rs` (pool provisioning and release):
  - a new helper (e.g. `trim_pool_target_cache(checkout) -> Result<bool, String>`), a cap const
    (~20 GB), and a trash naming scheme inside `target/` (e.g. `.trash-incremental-<ms>`) with the
    detached delete + leftover sweep reused from `delete_pool_trash_in_background` /
    `sweep_pool_trash`;
  - call it from `release_pool_checkout_impl` (after the branch/clean checks that may refuse, so
    a refused release trims nothing) and from `trim_pool_checkouts_impl` for every **free** pool,
    so the five pools held today are trimmed on the next dispatch instead of waiting for a
    release; `discard_and_release_pool_checkout_impl` inherits it through release;
  - best effort: an error is logged and the release still succeeds.
- **Check-run environment: no change.** The checks keep building with the same flags; the trim
  happens after the worker finished.
- Tests (src/app/worktrees.rs): a pool fixture with fake `target/debug/{incremental,build,deps}`
  and `target/llvm-cov-target` — after release the incremental/coverage/`.tmp*` entries are gone
  and `deps`/`build` remain; a below-cap pool is untouched; a trim error never fails the release;
  a held pool is never trimmed; the trash dir is swept.

### If the lead prefers (c) instead

The env hook is the same one sccache uses: `src/host/sccache.rs::apply_env` is called by
`run_command` (`src/tool/agent/shell.rs`), so shell, jobs, `run_checks`/`team_run_checks` and
proofs get it from one place; `src/agent/step_verify.rs` has its own call. Set
`CARGO_INCREMENTAL=0` there (consistently, for every command), and delete the existing
`target/debug/incremental` dirs once (the trim helper above does that), accepting one recompile per
pool when the flag first changes.

## 6. What this does not cover

- `node_modules/` per pool (not part of this step; `provision` keeps it and `release` never
  touches it).
- The lead checkout's 43.03 GB (23.13 GB incremental): not a pool, out of scope — but the same
  trim can be applied by hand when D: is tight.
- The sccache size cap (20 GiB, full): a possible follow-up if cold pool builds become common.
- Absolute timings: every number is relative to a machine running a check run. A quiet machine
  would be faster; the ratios (cold ≈ 56× warm; sccache ≈ 20%) are the useful part.
