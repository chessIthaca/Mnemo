+++
title = "CodeQL findings are fixed in code; tests live in *_tests.rs, which the scan skips"
created = "2026-12-10"
evidence = "tests random_32_values_differ_and_use_all_bytes, parse_32_hex_round_trips_and_rejects_wrong_lengths; CodeQL alerts #18-#31"
sources = ["file:src/remote/auth.rs", "file:src/remote/auth_tests.rs", "file:.github/codeql/codeql-config.yml", "file:src/config/keys.rs"]
commit = "988ef5f842256dc07a53d3eabcbb1675d5b681b8"
+++

Open CodeQL alerts in this repo are fixed in code, not dismissed (user decision, 2026-12-10).

Conventions this set:
- Test vectors, fixed test keys and test fakes belong in a separate `*_tests.rs` file, declared with `#[cfg(test)] #[path = "x_tests.rs"] mod tests;`. `.github/codeql/codeql-config.yml` lists `"**/*_tests.rs"` under paths-ignore, next to vendor/**. An inline `mod tests` in a source file IS scanned.
- Warnings and errors never print an OS keychain account name or the keys file path. CodeQL's rust/cleartext-logging treats `account` as sensitive, and the name also reveals which services hold keys. Say what failed in words and keep `{e}`.
- Random keys, tokens and nonces come from `getrandom::fill_uninit` on a `[MaybeUninit<u8>; N]` (src/remote/auth.rs random_32), never a zero-initialised `[0u8; N]` filled later: rust/hard-coded-cryptographic-value flags the zero literal. Build fixed-size arrays from slices with `<[u8; N]>::try_from(slice)`.
- random_32 used to join two UUID v4 values, which gave only 244 random bits. It now draws all 256 bits from the OS CSPRNG. The test random_32_values_differ_and_use_all_bytes checks that every nibble varies.
