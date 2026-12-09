# Vendored wry 0.58.2 — upstream 0.58.2 + OS-account SSO patch + hard-reload patch

This directory is a pristine copy of `wry 0.58.2` (the published
`wry-0.58.2.crate`, SHA-256 checked against crates.io) with **two** local
patches. It keeps upstream's version number — see "Version" below. It
succeeds the 0.57.2 copy (0.57.0 renumbered) — see "What changed vs the
0.57 port" below.

## Why this exists

Mnemo2's Browser pane is a native child WebView2 (the `mnemo2-browser`
webview, see `src-tauri/src/mnemo2/browser.rs`). Signing in to
Microsoft/AAD properties (e.g. `forms.cloud.microsoft`) from that webview
demanded an interactive login that the org's Conditional Access then
rejected, because the embedded WebView2 — unlike Edge — does not use the
Windows primary account for silent single sign-on.

WebView2 exposes exactly this switch:
`ICoreWebView2EnvironmentOptions::AllowSingleSignOnUsingOSPrimaryAccount`
(MS Learn: "used to enable single sign on with AAD and personal MSA
resources inside WebView; all AAD accounts connected to Windows are
supported"). wry builds the environment options itself and never sets
the flag, and Tauri 2's `WebviewBuilder` exposes no environment-options
hook — so app code cannot set it without patching wry. (Re-check on each
Tauri bump: if upstream ever adds such a hook, this patch becomes
droppable.)

## Patch 1: OS-account SSO

`src/webview2/mod.rs`, `create_environment`: one added call right after
`set_additional_browser_arguments`:

```rust
options.set_allow_single_sign_on_using_os_primary_account(true);
```

This applies to every WebView2 environment wry creates in-process (the
`mnemo2-shell` webview and the `mnemo2-browser` child). The shell only
ever loads local app content, so SSO there is inert; the Browser pane is
the beneficiary. Mnemo2 clears the `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`
env var at startup (`run()` in `src-tauri/src/mnemo2/mod.rs`); whatever
that variable carries, the WebView2 loader applies independently of the
options object, so the patch does not interact with it.

## Patch 2: hard reload

The Browser pane's Reload button performed a normal WebView2 reload —
`ICoreWebView2::Reload()` serves cached subresources, so pages came
back out of sync with their server state (stale JS/CSS after a
redeploy; only devtools could force a real refresh). WebView2 has no
native hard-reload API and Chromium ignores `location.reload(true)`,
but the DevTools protocol has exactly this: CDP `Page.reload` with
`{"ignoreCache":true}` via `ICoreWebView2::CallDevToolsProtocolMethod`
(Page.reload + ignoreCache is documented in the CDP spec — see Upstream
below; MS Learn's own example for the API is `Runtime.evaluate`). Tauri's
`Webview::reload` exposes no ignore-cache hook, so the patch lives here.

`src/webview2/mod.rs`, `reload()`: issues the CDP call (fire-and-forget
— the completion handler discards both the error code and the JSON
result) and falls back to plain `Reload()` when the call itself fails.
Every in-process webview2 reload goes through this path, and only the
Browser pane's Reload button ever calls it (`browser_reload` in
`src-tauri/src/mnemo2/browser.rs`; the `mnemo2-shell` webview is never
reloaded), so the blast radius is exactly that button.

## What changed vs the 0.57 port

- Base moved `0.57.0` -> `0.58.2`, the version `tauri-runtime-wry`
  2.13.0 requires (`wry = "0.58.2"`). Both patches carried over
  **verbatim**, code and `// Mnemo patch` comments alike — the anchors
  are unchanged: `set_additional_browser_arguments` is still immediately
  followed by `set_are_browser_extensions_enabled` in
  `create_environment`, and `reload()` was still the stock
  `unsafe { self.webview.Reload() }` body.
- wry 0.58 moves to edition 2024 with MSRV 1.92; the repo's
  `rust-toolchain.toml` pins 1.99.1, so this costs nothing. `once_cell`
  is dropped; `webview2-com` stays at 0.39 and the `windows` crate at
  0.62, so the Windows dependency tree is unchanged.
- The Windows backend itself did change outside the two patched
  functions: `webview2/drag_drop.rs` reworks the `DragDropController`
  lifetime (the container's subclass now drops it on `WM_DESTROY`, and
  `FileDropSource` is new); `webview2/util.rs` resolves the module
  instance via `__ImageBase` (`get_instance_handle`); and
  `InnerWebView::drop` detaches the parent subclass only for non-child
  webviews. These are upstream changes, left unpatched; only an app
  smoke test (Browser pane navigation, drag-drop, new-window handling)
  exercises them. The Linux (gtk 0.19, webkit2gtk 3) and mobile
  backends moved too.
- Neither wry 0.58.2 nor `tauri-runtime-wry` 2.13.0 offers an
  environment-options hook for `AllowSingleSignOnUsingOSPrimaryAccount`
  or an ignore-cache reload, so both patches stay.
- The `HSTRING` import (`windows::{..., core::{BOOL, HSTRING, ...}}`)
  and the `webview2_com::{Microsoft::Web::WebView2::Win32::*, *}` glob
  still provision the CDP handler type, so neither patch needed an
  import change.
- The copy is no longer renumbered (see "Version"), and the guard tests'
  version tests move with it: `vendored_wry_is_0_58_2` in
  `wry_sso_patch.rs` and `wry_hard_reload_patch.rs` asserts `0.58.2`
  (they asserted the renumbered `0.57.2`).

## Keeping it honest

`src-tauri/tests/wry_sso_patch.rs` asserts the SSO invariant: the SSO
call sits in `create_environment` between options construction and
`CreateCoreWebView2EnvironmentWithOptions`, and its
`vendored_wry_is_0_58_2` test asserts the vendored version is 0.58.2.
`src-tauri/tests/wry_hard_reload_patch.rs` asserts the hard-reload
invariant: `reload()`'s primary path is the CDP `Page.reload` +
`ignoreCache` call with `Reload()` only as the error fallback, and its
`vendored_wry_is_0_58_2` test asserts the vendored version is 0.58.2.
Both invariant tests fail on pristine 0.58.2, so a vendor refresh can
never silently drop either patch.

## Version

The vendored copy keeps upstream's version, `0.58.2`, and is not
renumbered. `tauri-runtime-wry` 2.13.0 (via tauri 2.13) requires
`wry = "0.58.2"` (`^0.58.2`), and 0.58.2 is the newest wry release, so
any higher number would collide with a future upstream release.
`Cargo.lock` tells the patched copy apart from the registry crate by its
path source: the `wry` entry has no `source =` line, and the
`[patch.crates-io] wry = { path = "vendor/wry" }` override never shows
up as `[[patch.unused]]`. `cargo_lock_keeps_the_vendored_patches`
(`tests/integration/ci_workflow.rs`) enforces both.

## Upstream

- wry: https://github.com/tauri-apps/wry (tag `wry-v0.58.2`)
- MS Learn — ICoreWebView2EnvironmentOptions:
  https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2environmentoptions
- MS Learn — ICoreWebView2::CallDevToolsProtocolMethod:
  https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2#calldevtoolsprotocolmethod
- CDP — Page.reload:
  https://chromedevtools.github.io/devtools-protocol/tot/Page/#method-reload

Registry packaging artifacts (`.cargo-ok`, `.cargo_vcs_info.json`,
`Cargo.lock`, `Cargo.toml.orig`, `CHANGELOG.md`, `MOBILE.md`,
`renovate.json`, `rustfmt.toml`, `SECURITY.md`, `.gitignore`,
`.license_template`, `.cargo/`) were pruned, as in the previous vendored
copies, to keep the tree to source + licenses + README. The
`# See Cargo.toml.orig for the original contents.` line is dropped from
`Cargo.toml` because that file no longer ships.
