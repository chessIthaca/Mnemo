+++
title = "OS keychain account names are compared case-insensitively (Windows Credential Manager folds case)"
created = "2026-12-08"
evidence = "cmdkey probe on Windows 11 (2026-12-08): /generic:mnemo-casetest.probe listed and deleted via MNEMO-CASETEST.PROBE. Tests case_only_rename_keeps_the_keychain_item, keychain_names_differing_only_in_case_are_refused, cache_write_clears_every_letter_case_of_the_account. The cache-only skip lost a key in the discarded lean arm (audit repro: switch in P1, delete from P2, re-switch in P1)."
sources = ["file:src/config/keys.rs", "file:src/config/keychain.rs", "commit:d7a83e88"]
commit = "d7a83e88af72e48483a0949c3d711a919816a78d"
+++

Windows Credential Manager matches generic credential target names without regard to case. A credential written as `x.mnemo` is found and deleted through `X.MNEMO`. Because keyring stores Mnemo's endpoint keys as `<endpoint>.mnemo` there, `openai` and `OpenAI` are one item. Mnemo's keychain storage therefore:
- skips deleting any account still referenced in any letter case (a case-only rename keeps its item);
- refuses a keychain-mode save in which two keychain-held endpoint names differ only in case;
- clears every case spelling from the process-wide keychain cache on a write or delete.

The macOS Keychain matches accounts exactly, so on macOS a case-only rename leaves the old-spelling item behind. No key is lost; this is accepted as a known leftover.

Also by design, the keychain cache is per process and remembers found, missing and refused answers. A key changed by another process, or access allowed later, is seen after a restart or when the key is entered again. A keychain write is skipped only when keys.toml on disk already references the account and the cached value matches; skipping on the cache alone loses keys across two instances.
