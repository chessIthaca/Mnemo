## ADDED Requirements

### Requirement: A broken Rust build cache is healed and the command retried once
When a cargo check command fails and its output shows both that rustc did not finalize an incremental compilation session directory and a link failure (an undefined symbol, or a failed linking step), the system SHALL clean every package of the checkout's own workspace, as listed by cargo metadata, in that command's own target folder, and SHALL run the same command exactly once more; the retry's result SHALL be the check's result and the command's headline SHALL say what was healed. A compile error, a test failure, a lint finding, a timeout or a non-cargo command SHALL never trigger it. A check whose retry fails the same way SHALL be recorded as failed, with a headline that names the cleaned crates and whether the build cache server was restarted. It SHALL apply to every check run and to a worker's own run_checks; a regression proof's run SHALL get the same heal and retry, and the proof SHALL judge the retry's run by its own rules, with the heal named in the outcome's text. `[heal] incremental_cache = false` in .coding/checks.toml SHALL turn it off.

**Why:** On Windows a build can leave a workspace crate's library inconsistent after rustc fails to finalize its incremental session with Access is denied; the next link fails with an undefined anon symbol. The broken libraries are in target/<profile>/deps, so deleting the incremental folder does not help, while cleaning the workspace's own crates does. The check failed as if the code were broken, the merge was refused, and the lead cleaned up by hand. Both markers are required because a plain link error is a real failure; one retry only, so a real breakage is never hidden behind repeated cleans.

**Decisions:**
- The crate list comes from cargo metadata --no-deps, never a hard-coded list, so any Rust project's checks get the heal.
- The note rides in the command's headline, which the notice, the recorded check detail and the Checks view already show, so no project changes its checks.toml.
- The setting is read from the checkout the command runs in, so a worker session's own run_checks and Mnemo's runs agree without new wiring.
- Superseded during plan ebcbdbef: "When a cargo check command fails and its output shows both that rustc did not finalize an incremental compilation session directory and a link failure (an undef…" — rejected because The drift preview showed the first text contradicted the proof rule that a failing run which never ran the named test is inconclusive, not red: a proof's retry must be judged by the proof's own rules, only a check's retry is reported as a failure.

#### Scenario: A broken cache is healed
- **WHEN** a cargo test check fails with the incremental-session marker and an undefined symbol
- **THEN** every workspace package is cleaned in that command's target folder and the command runs once more
- **AND** a passing retry records the check as passed with 'healed a broken incremental cache' in its headline

#### Scenario: A plain failure is not healed
- **WHEN** a check fails with only a link error, a compile error, a test failure or a timeout
- **THEN** nothing is cleaned and the command is not retried

#### Scenario: The heal does not help
- **WHEN** a check's retry fails again with both markers
- **THEN** the check is recorded as failed, and its headline says the heal did not help, names the cleaned crates and says whether sccache was restarted

#### Scenario: The heal is switched off
- **WHEN** checks.toml has [heal] incremental_cache = false
- **THEN** a failure with both markers is reported as before

