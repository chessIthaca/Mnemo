# project-lifecycle: sections edited by plan 53f12c4f

## Purpose
the purpose names the exclude entries written each time a project opens

Opening, creating and switching projects: the Start screen and picker, the registry in `projects.toml`, scaffolding a new project write-if-missing (`.coding/`, `agent.md`, the shipped skills, the managed `.gitignore`/`.gitattributes` entries), keeping Mnemo's per-machine files out of Git through the repository's local exclude file each time a project opens, eager store seeding, the one-live-instance claim on a project, the workbench layout a project remembers, and the rule that a checkpoint commit stays on the working branch. `worker-lifecycle` owns the worker pool and its placement; `instance-host` owns the process and the machine-wide sharing; `config-files` owns `projects.toml`'s format and save path; `llm-trace`, `plan-cards`, `code-index` and `memory-store` own the workbench tabs this capability lays out; this capability owns the project's own lifecycle.
