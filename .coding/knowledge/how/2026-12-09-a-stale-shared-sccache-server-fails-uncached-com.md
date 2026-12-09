+++
title = "a stale shared sccache server fails uncached compiles with \"error writing dependencies ... deps.d: The system cannot find the path specified\""
created = "2026-12-09"
evidence = "2026-12-09: Mnemo's worker check run of workspace clippy failed with deps.d paths under D:\\repos\\FactoryGame\\.worktrees\\pool-4\\target\\tmp (that folder did not exist; the sccache servers had started at 06:22). cargo test at the same tip passed. A rerun with RUSTC_WRAPPER unset exited 0 with no diagnostics."
commit = "ce5b5b64c3a1d6c09f3b06cb2a6ad4add5a3e63c"
+++

On this machine, RUSTC_WRAPPER=sccache (user env, SCCACHE_DIR D:\packages\sccache) and one sccache server is shared by every project (Mnemo, FactoryGame) and every worker checkout. The server inherits TMP from whichever cargo process started it, which can be a worker checkout's `target\tmp`. Once that checkout is deleted (Mnemo's worktree pool removes them), every compile the server has not cached fails like this:
`error: error writing dependencies to `<deleted checkout>\target\tmp\sccacheXXXX\deps.d`: The system cannot find the path specified. (os error 3)`
Many crates then report "could not compile". Cached compiles still pass, so one check command (e.g. clippy) can fail while cargo test passes at the same tip.

The diagnosis is that the path names a checkout that no longer exists, often in another project. It is an environment failure, not the change.

To verify a tip anyway, run the command with the wrapper off: `RUSTC_WRAPPER= cargo clippy --manifest-path <checkout>/Cargo.toml --workspace --all-targets`. Record that as the check, with the reason in its detail.

The lasting fix is restarting the server (`sccache --stop-server`; the next compile starts a fresh one). The server is shared, so ask the user or coordinate first: stopping it fails compiles in flight in other projects.
