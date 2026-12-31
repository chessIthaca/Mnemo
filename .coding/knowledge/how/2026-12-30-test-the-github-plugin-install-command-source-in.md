+++
title = "test the GitHub plugin install (command source) in a throwaway Claude setup"
created = "2026-12-30"
evidence = "Real install accepted by the user in a throwaway setup on Windows with Claude Code 2.1.332, 2026-12-30; macOS not tried."
sources = ["file:.claude-plugin/marketplace.json", "file:mnemo2/plugin/README.md", "test:mcp_plugin_dir_prints_one_absolute_path"]
commit = "c9b0b46b92ec7a572695cccec9eae31c0ee7eebe"
+++

The root marketplace's `mnemo` entry is a `command` source in copy mode: Claude Code runs `".mnemo/bin/mnemo2-mcp" plugin-dir` from the home directory and copies the printed folder.

Test without touching the real setup: make a folder with `home/.mnemo/bin/mnemo2-mcp.exe`, `home/.mnemo/claude-plugin/plugin/` (the tracked files of mnemo2/plugin plus `bin/mnemo2-mcp.exe`), an empty `cfg/` and a copy of the root marketplace. Run `claude` with USERPROFILE and HOME set to that home, CLAUDE_CONFIG_DIR set to cfg, MNEMO_HOME, CLAUDECODE and CLAUDE_CODE_* unset, DISABLE_AUTOUPDATER=1. `claude plugin install mnemo@mnemo` needs a person in a real terminal: it shows the command and asks y/N; never pass --yes for the user. Afterwards `claude mcp list` must say Connected.

Facts that cost time:
- `claude mcp list` does not re-run the command. A session does, and `claude -p hi --debug-file x.txt` without a login is enough (no model call); look for "Plugin autoupdate" in the log.
- The re-run happens in the background after the plugins are loaded: the first session after a Mnemo update still runs the old copy, the next one the new copy (cache folder `<version>-<content hash>`).
- With Mnemo removed later, the re-run fails with a logged warning only and the installed copy keeps working. An install without Mnemo fails with exit 1 and "The system cannot find the path specified."
- The quotes in the command are required on Windows: cmd.exe reads `/bin` as a switch otherwise.
- One zip with `mnemo2-mcp` and `mnemo2-mcp.exe` in the same bin/ does not work on Windows: Claude Code starts the file without an extension and fails with "EUNKNOWN: unknown error, uv_spawn".
