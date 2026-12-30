Anyone with the Mnemo2 app installed can run `claude plugin marketplace add chessIthaca/Mnemo` and `claude plugin install mnemo@mnemo` and get a working plugin that always matches their installed Mnemo2.

**Why.** The repository root already is a marketplace (`.claude-plugin/marketplace.json`), but its `mnemo` entry points at `./mnemo2/plugin`, whose `bin/mnemo2-mcp` helper is git-ignored. Checked on 2026-12-30 with Claude Code 2.1.332: the install from GitHub reports success, and then `claude mcp list` says "Failed to connect" for `plugin:mnemo:mnemo`, and every hook has no program to run.

**Approach.** The `mnemo` entry becomes a `command` source: Claude Code runs a command on the user's machine that prints the plugin folder, and copies that folder. The installed app already writes a complete plugin with its helper to `<config>/claude-plugin/plugin` at every start (`install_bundled` in `src-tauri/src/mnemo2/claude_code.rs`), so the helper only has to print that path. Claude Code runs the command again once per session, so the plugin follows the installed app by itself.

**Facts checked by the lead.**
- Hooks and MCP servers are started without a shell, so on Windows the helper must be a real `.exe`. A script launcher cannot replace it.
- The command `".mnemo/bin/mnemo2-mcp" plugin-dir`, run from the home directory, works in both `cmd.exe` and `sh`. The quotes are required: without them `cmd.exe` reads `/bin` as a switch. Claude Code runs the command through `cmd.exe` on Windows and `sh` elsewhere, from the home directory.
- Claude Code accepts the output only when it is exactly one absolute path with exit code 0. The folder may be at most 256 MiB in copy mode. Link mode is refused on Windows.
- `claude plugin install` shows the command and asks the user to accept it. Without a terminal it does not run it.
- `claude plugin marketplace list --json` gives `{"name":"mnemo","source":"github","repo":"chessIthaca/Mnemo","installLocation":"..."}` for this marketplace.
- A relative source still works for `mnemo-workers`: it has no binary, and Claude Code clones the repository.

**Decisions.**
- Rejected: a release zip holding the helpers for both systems. With `mnemo2-mcp` and `mnemo2-mcp.exe` in one `bin/`, Claude Code on Windows starts the file without an extension and fails with "EUNKNOWN: unknown error, uv_spawn" (tested).
- Rejected: checking the helpers in (44 MB per system and release), and a Node launcher (Claude Code does not bring Node).
- The Mnemo2 app stays a requirement. The plugin has no use without it.
- Mnemo never passes `--yes` to `claude plugin install` for this marketplace: accepting the command is the user's decision.
- A custom `MNEMO_HOME` is not supported on this route, because the command names `.mnemo` in the home directory. Those users keep Settings > Claude Code > Connect.
- Developers get their own marketplace file under `mnemo2/`, because the root entry no longer points at the checkout's plugin.

**Verify.** `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::claude_code`, `cargo test -p mnemo2-app --features slow-e2e --test mcp_cli_e2e`, `npm test --workspace mnemo2`, `npm run check --workspace mnemo2`, then the worker checks in `.coding/checks.toml`: `cargo test --workspace --no-fail-fast` and `cargo clippy --workspace --all-targets`.
