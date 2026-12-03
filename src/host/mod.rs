// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Host-side wiring shared by every frontend (the Mnemo2 Tauri app and the
//! headless API/embedders): the brain builder + its host-notifier seam, the
//! shared agent-spawn path + lifecycle bookkeeping, startup helpers, the
//! maintenance busy-flag, and the startup code-graph index progress. Nothing
//! in this module may depend on Tauri or on the app crate.

// 3a.1 (D1): the brain module compiles on EVERY feature combination — the
// feature-gated pieces (the bundled ONNX embedder, the shared headless
// browser) are gated at their own sites inside the module, with runtime-
// optional wiring (the hash embedder / no browser) on the bare build.
pub mod brain;
pub mod config_watcher;
pub mod embed_download;
pub mod index_progress;
pub mod disk;
pub mod laya;
pub mod machine_slots;
pub mod util;
// The machine-wide shared models host (plan d3336a8a step 2): the
// `mnemo-models` binary's serve loop plus the instances' attach/spawn
// client. Feature-gated like the bundled embedder it serves — a light
// build has no models to share and keeps today's in-process behaviour.
#[cfg(feature = "embeddings")]
pub mod models_host;
pub mod sccache;
pub mod maintenance;
pub mod memory_watcher;
pub mod notifier;
pub mod rewire;
pub mod runtime;
pub mod shared_service;
pub mod startup;
