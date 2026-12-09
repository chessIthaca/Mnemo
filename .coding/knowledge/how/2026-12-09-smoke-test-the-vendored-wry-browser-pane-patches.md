+++
title = "smoke-test the vendored-wry Browser pane patches (SSO, hard reload, close/reopen) after a rebuild"
created = "2026-12-09"
evidence = "Run on 2026-12-09 against the tauri 2.13 / wry 0.58.2 rebuild: SSO account tile signed in without a password; Reload requests carried no-cache; close/reopen and tab switching worked."
sources = ["file:mnemo2/src/lib/store/project.ts:169", "file:src-tauri/src/mnemo2/project.rs:199", "file:vendor/wry/PATCHES.md"]
commit = "9de1ccb39bf08f056c604c635fe1fba6d85bee12"
+++

After `npm run rebuild:mnemo2`, the Browser-pane hand check (DECISION on vendored wry, step 8) can be run by an agent with computer use:
1. Use a second Mnemo2 instance on a throwaway git repo: it gets its own WebView2 profile with no cookies, so a sign-in there can only come from the OS-account SSO patch. `--project <root>` opens only projects registered in ~/.mnemo/projects.toml (openExternalRoot never adds one), and computer use cannot drive the Open folder / New project pickers (the file-dialog guard blocks typing in the Folder box and browsing once it shows a drive name). So back up projects.toml, append a `[[project]]` entry for the scratch repo (write it with a quoted heredoc: printf eats the backslashes), start `target/release/mnemo2.exe --project <root>`, and restore the backup after closing that instance.
2. SSO: navigate the pane to https://forms.cloud.microsoft/. Pass = login.microsoftonline.com lists the Windows account as "Signed in" and picking it signs in with no password prompt. Never type credentials; stop at any terms/consent page.
3. Hard reload: run a local Node server that serves a page plus a script with `Cache-Control: max-age=3600` and logs request headers. Visiting the page a second time normally must not request the script (it comes from cache). The pane's Reload button must re-request every resource with `cache-control=no-cache pragma=no-cache`.
4. Close the side panel and reopen it, and switch to another Workbench tab and back. The native webview must hide and come back with no leftover surface, and Reload must still hard-reload.
A locked screen makes computer-use screenshots empty (0x0) while LogonUI.exe runs; wait for the unlock.
