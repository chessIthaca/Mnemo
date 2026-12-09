## Decisions

- 2026-12-09: no spec impact: Apart from the regression-proof rule added here, no specified behaviour changes for tier-ladder, memory-store, memory-search, remote-workers, instance-host, project-lifecycle, llm-providers or llm-trace: file names, contents, error messages, backups and renames stay byte-identical; only an fsync of the temp and a best-effort directory sync are added.
- 2026-12-09: no spec impact: The integration check step is verification only: it runs the existing checks and changes no file or behaviour.
