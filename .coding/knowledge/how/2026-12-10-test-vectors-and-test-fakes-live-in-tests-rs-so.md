+++
title = "test vectors and test fakes live in *_tests.rs so CodeQL skips them"
created = "2026-12-10"
evidence = "src/remote/auth.rs random_32 uses getrandom::fill_uninit; .github/codeql/codeql-config.yml paths-ignore has **/*_tests.rs; test random_32_values_differ_and_use_all_bytes reproduces the 244-bit two-UUID defect (red: \"high nibble of byte 6 kept the value 4 in all 64 draws\")."
sources = ["file:src/remote/auth.rs:119", "file:.github/codeql/codeql-config.yml:11", "file:src/remote/auth_tests.rs:110"]
commit = "b4a89898c11eb589d2324f9c52774b4e603b2ec1"
+++

CodeQL flagged deliberate test material as security defects: RFC 4231 HMAC vectors and fixed keys inside `#[cfg(test)] mod tests` produced rust/hard-coded-cryptographic-value alerts, and test fakes panicking with an account name (or an assert printing the error text) produced rust/cleartext-logging alerts. Convention now in force: tests that must contain a secret-shaped literal or a message naming an account live in a sibling `*_tests.rs` file declared as `#[cfg(test)] #[path = "..._tests.rs"] mod tests;` (precedent src-tauri/mnemo2-app/src/mnemo2_mcp/hooks.rs, src-tauri/src/mnemo2/git_fake/contract_tests.rs), and `.github/codeql/codeql-config.yml`'s `paths-ignore` lists `**/*_tests.rs`. Related: a `[0u8; 32]` literal that is filled and then returned reads as a hard-coded key to CodeQL — fill `[MaybeUninit<u8>; 32]` with `getrandom::fill_uninit` (getrandom 0.4 is already in Cargo.lock via uuid, so no second copy) or build the array with `<[u8; 32]>::try_from(slice)`.
