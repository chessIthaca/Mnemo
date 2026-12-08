// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

#![deny(warnings)]

//! Mnemo2's minimal Tauri host.
//!
//! Mnemo2 is an application built on the headless engine, with its own IPC
//! surface rather than a copy of another app's. This module owns only the
//! desktop shell and the lead-session bridge.

/// The headless-engine-backed lead conversation.
pub mod runtime;

/// Durable Phase 3 review and merge records.
pub mod phase3;

/// The project's startup code-index and memory passes, as one status.
pub mod indexing;

/// The real worker team runtime.
pub mod team;

/// The app's one worker hub: the listener paired nodes connect to, and the
/// services (model clients, memory, catalog) it answers for the open project.
pub mod remote_hub;

/// The turn tag a team notice's first line carries, so a stale notice is
/// dropped at delivery.
pub(crate) mod notice_tag;

/// The one-time removal of the retired Laya classifier's files at start.
pub(crate) mod laya_cleanup;

/// The dispatch-time routing hint (kNN over past outcomes) and the dispatch
/// routing log's rows.
pub mod dispatch_routing;

/// The routing eval's core (the dispatch log's proven cases and the kNN /
/// lead-tier report) — used by the mnemo2-app package's mnemo2_route_eval example.
pub mod route_eval;

/// The memory recall eval's core (the hand-written question set, `score_run`,
/// `memory_eval.json`) — shared by the `mnemo2-app` package's
/// `mnemo2_memory_eval` example CLI (plan 373dec00, step 1).
pub mod memory_eval;

/// Label candidates export and imported-label validation for the kNN routing
/// overlay (plan d4d7605c, step 3) — shared by the `mnemo2-app` package's
/// `mnemo2_route_labels` example CLI and the lead's judging pass.
pub mod route_labels;

/// Best-effort naming of the processes holding a worker checkout's files.
pub mod lock_holders;

/// Durable per-project usage and cost accounting.
pub mod usage;

/// Mnemo2's one model-pricing rule (Cost, team telemetry, and Trace share it).
pub mod pricing;

/// The Cost tab's spend and savings insight commands.
pub mod insights;

/// The Plans tab's backlog section: the project's `.coding/backlog.jsonl`
/// ideas, read and edited in place.
pub mod backlog;

/// The lead's team ledger for the TeamLead workflow.
pub(crate) mod ledger;

/// Host-side batching of streamed deltas before they cross into the window.
pub(crate) mod delta_batch;

/// The routing hint's dispatch decisions travelling with the project's git
/// checkout and the installer: the bundle's export, the import check, and
/// the answer to a conflicting copy.
pub(crate) mod laya_learnings;

/// The typed Tauri command surface for the lead conversation.
pub mod ipc;

/// Real project registry access and folder picking.
pub mod project;

/// Read-only worker diffs and screenshot artifacts for the workbench.
pub mod workbench;

/// The Graph tab's code-graph commands (status, search, neighbourhood,
/// impact, entry points, context).
pub mod graph;

/// The Graph tab's whole-graph overview: the graph aggregated into directory
/// modules (or drawn symbol by symbol), for the tab's opening view.
pub mod graph_overview;

/// The native child-WebView2 Browser pane and its non-Windows fallback.
pub mod browser;

/// The Files tab: a lazy, Git-aware project tree and a read-only viewer,
/// confined to the project root.
pub mod files_view;

/// The Trace tab: the engine's shared LLM request log (list, one detail,
/// clear). One log per engine, so the lead's and every worker's requests
/// are in it together.
pub mod trace_view;

/// The Git tab: branches and their distance from `main`, the newest commits,
/// and the one write it performs — a local fast-forward of `main`.
pub mod git_view;

/// The per-instance run file the `mnemo2-mcp` helper finds a live Mnemo2 by.
pub mod run_file;

/// The machine-wide instances overview: every running Mnemo2, its open
/// project, its workers and today's cost, probed over the run files.
pub mod instances;

/// Settings > Tiers: the top control, the `[routing]` snapshot and the
/// routing log summary.
pub mod routing_settings;

/// The Safety settings commands (approval mode, the project's safety rules,
/// the git commands that always ask, and where the endpoint API keys are
/// stored) — the backend of the Settings dialog's Safety page (plan
/// f1bd54e5, key storage in plan 0e0f44ec).
pub mod safety_settings;

/// The MCP server settings commands (list/save/test the global and
/// project `mcp.toml` sets) — the backend of the Settings dialog's MCP
/// servers page (plan f1bd54e5).
pub mod mcp_settings;

/// The Appearance & sounds settings commands (the three `[ui] sound_*`
/// toggles and the stored theme) — the backend of the Settings dialog's
/// Appearance page (plan f1bd54e5).
pub mod appearance_settings;

/// The Claude Code plugin and its helper: the copy the app writes into
/// `<config>/claude-plugin` at every start, and the Settings → Claude Code
/// commands that connect it to Claude Code (plan 5b9975c1).
pub mod claude_code;

/// Mnemo2's self-update: the background check against the GitHub release
/// feed, the quiet download, and the install at restart (plan f3d43b57).
pub mod updates;

/// The Specs settings commands (OpenSpec schema list/resolve/add/fork,
/// artifact templates and instructions, the project `config.yaml`, the
/// plan preview, the specs status and the optional `openspec validate`)
/// — the backend of the Settings dialog's Specs page (plan 3ec1abde).
pub mod specs_settings;

/// The `[window] close` behaviour: what closing the main window does
/// (hide to the tray, quit, or today's automatic rule), its `mnemo2.toml`
/// table and the once-per-run tray notification (plan c5b76b54).
pub mod window_settings;

/// Freeze reports for Mnemo2's main thread.
pub mod hang;

/// The main window's remembered size and position.
pub mod window_geometry;

/// The local endpoint for an external lead (Claude Code over MCP).
pub mod mcp_server;

/// Compact model names for external worker displays.
pub mod model_label;

/// Model-role settings for the Models and Savings pages: per-task
/// models, vision, the code-indexing (embedding) model with install
/// progress, optimizer levers and budget caps.
pub mod model_settings;

/// The Memory tab's read-only command surface: the project's knowledge
/// records and memories, one record's Markdown with its backlinks, and the
/// Diagnostics card (embedder status, per-tier counts, recall test).
pub mod memory_view;

/// The Memory tab's upkeep: clean up, rebuild search, rebuild index.
pub mod memory_maintenance;

/// The UI log: every popup and every uncaught frontend error, appended to
/// `<project>/.coding/logs/mnemo2-ui.jsonl` (or the config dir's `logs/` when no
/// project is open) so a popup that vanished before it could be read can still
/// be looked up.
pub mod ui_log;

/// Does merged work hold up? The per-model and per-tier quality report over
/// the routing log (plan dac2028d): first-pass share, fix rounds, reverts and
/// bug-fix follow-ups.
pub mod quality;

/// Edit attempts and their failures by cause, read back from the persisted
/// worker transcripts for the Quality tab's `Edits` section (plan f89fd63d
/// step 5).
pub mod edit_outcomes;

/// The in-memory `Git` fake for logic tests and its contract tests against
/// real git (plan 347f4f78).
#[cfg(test)]
mod git_fake;

/// `TestGit`: the test fixtures' one API over real git and the fake.
#[cfg(test)]
mod test_git;

/// The 10-second real-time budget for team and runtime tests.
#[cfg(test)]
pub(crate) mod test_budget;

/// A liveness command used by the frontend to distinguish the Mnemo2 host
/// from any other Tauri WebView, which also exposes `__TAURI_INTERNALS__`.
#[tauri::command]
fn mnemo2_host_ping() -> &'static str {
    "pong"
}

/// What the command line asked for: `mnemo2 [--hidden] [--project <path>]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartArgs {
    /// Start with the main window hidden, living in the tray.
    pub hidden: bool,
    /// A project folder the frontend should open on startup.
    pub project: Option<String>,
}

/// Read [`StartArgs`] from the process arguments (without the program name).
/// Unknown arguments are ignored; the last `--project` wins.
pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> StartArgs {
    let mut parsed = StartArgs::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--hidden" {
            parsed.hidden = true;
        } else if arg == "--project" {
            parsed.project = args.next().filter(|path| !path.is_empty());
        } else if let Some(path) = arg.strip_prefix("--project=") {
            parsed.project = Some(path.to_string()).filter(|path| !path.is_empty());
        }
    }
    parsed
}

/// The tray's "Workers" line.
fn workers_label(running: usize) -> String {
    format!("Workers: {running} running")
}

/// The title shown on the main window (the Windows taskbar button) and the
/// tray tooltip, so instances running on different projects can be told apart.
fn window_title(project: Option<&std::path::Path>) -> String {
    match project {
        None => "Mnemo2".to_string(),
        Some(root) => format!("Mnemo2 - {}", root.display()),
    }
}

/// Update the main window title and tray icon tooltip to reflect the current
/// open project (or lack thereof).  Failures are ignored on purpose — they
/// must never fail an open or close.
pub(crate) fn show_open_project(app: &tauri::AppHandle, project: Option<&std::path::Path>) {
    use tauri::Manager as _;

    let title = window_title(project);
    if let Some(window) = app.get_window("main") {
        let _ = window.set_title(&title); // ignores failure on purpose
    }
    if let Some(tray) = app.tray_by_id("mnemo2") {
        let _ = tray.set_tooltip(Some(&title)); // ignores failure on purpose
    }
}

/// How many worker turns are running on the open project. Also what the
/// external lead's `/app/quit` route reports and refuses on.
pub(crate) async fn running_workers(app: &tauri::AppHandle) -> usize {
    use tauri::Manager as _;

    let Some(state) = app.try_state::<ipc::Mnemo2State>() else {
        return 0;
    };
    match state.open_team().await {
        Some(team) => team.live_worker_turns().await,
        None => 0,
    }
}

/// Quit from the tray, asking first while workers are running.
fn request_quit(app: &tauri::AppHandle) {
    use tauri_plugin_dialog::{DialogExt as _, MessageDialogButtons, MessageDialogKind};

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let running = running_workers(&app).await;
        if running == 0 {
            app.exit(0);
            return;
        }
        let quitting = app.clone();
        app.dialog()
            .message(format!(
                "{running} worker(s) are still running. Quitting interrupts them; their branches and transcripts are kept."
            ))
            .title("Quit Mnemo2?")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Quit".to_string(),
                "Keep running".to_string(),
            ))
            .show(move |confirmed| {
                if confirmed {
                    quitting.exit(0);
                }
            });
    });
}

/// The tray icon: open Mnemo2, a live worker count, and quit.
fn install_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let open = MenuItem::with_id(app, "open", "Open Mnemo2", true, None::<&str>)?;
    let workers = MenuItem::with_id(app, "workers", workers_label(0), false, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &workers, &quit])?;
    let mut tray = TrayIconBuilder::with_id("mnemo2")
        .tooltip(window_title(None))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => mcp_server::show_main_window(app),
            "quit" => request_quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                mcp_server::show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    // A cheap tick keeps the count current without tracking every event.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut shown = 0;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let running = running_workers(&app).await;
            if running != shown {
                shown = running;
                let _ = workers.set_text(workers_label(running));
            }
        }
    });
    Ok(())
}

/// Check every 30 s that the run file still exists and write it again if it
/// does not, so the helper keeps finding this instance. Ends with the file's
/// removal at exit.
fn keep_run_file(run_file: std::sync::Arc<run_file::RunFileHandle>) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(run_file::RESTORE_EVERY).await;
            if run_file.is_removed() {
                return;
            }
            match run_file.restore_if_missing() {
                Ok(true) => eprintln!("mnemo2: the run file had disappeared; wrote it again"),
                Ok(false) => {}
                Err(error) => eprintln!("mnemo2: could not restore the run file: {error}"),
            }
        }
    });
}

/// Start the local endpoint for an external lead and publish its run file.
/// The app still works without it, so failures are logged, not fatal.
fn start_endpoint(app: &tauri::AppHandle) {
    use tauri::Manager as _;

    let config_dir = mnemo::config::resolve_config_dir(None);
    run_file::prune_stale(&config_dir, crate::instance_marker::pid_alive);
    let token = run_file::new_token();
    let host = std::sync::Arc::new(mcp_server::AppLeadHost::new(app.clone()));
    let server = tauri::async_runtime::block_on(mcp_server::McpServer::start(
        host,
        token.clone(),
        mcp_server::ServerOptions::default(),
    ));
    let server = match server {
        Ok(server) => server,
        Err(error) => {
            eprintln!("mnemo2: could not start the local MCP endpoint: {error}");
            return;
        }
    };
    match run_file::RunFileHandle::create(&config_dir, server.port(), token) {
        Ok(run_file) => {
            let run_file = std::sync::Arc::new(run_file);
            keep_run_file(run_file.clone());
            let state = app.state::<ipc::Mnemo2State>();
            state.install_endpoint(server, run_file);
        }
        Err(error) => eprintln!("mnemo2: could not write the run file: {error}"),
    }
}

/// Whether the window starts hidden and hides instead of closing. `--hidden`
/// only works with a tray icon to bring the window back from; without one the
/// window stays visible and closes normally, or it could never be reached.
fn starts_hidden(hidden: bool, tray_ok: bool) -> bool {
    hidden && tray_ok
}

fn install_shell(
    app: &tauri::AppHandle,
    started_hidden: bool,
    tray_ok: bool,
    config_dir: std::path::PathBuf,
) -> tauri::Result<()> {
    use tauri::Manager as _;
    use tauri::{PhysicalPosition, PhysicalSize, WebviewBuilder, WebviewUrl, WindowBuilder};

    // The window starts hidden: a remembered geometry, when there is one,
    // is applied before the shell exists, so restoring never flashes the
    // default centred 1440x900 first.
    let window = WindowBuilder::new(app, "main")
        .title(window_title(None))
        .inner_size(1440.0, 900.0)
        .min_inner_size(360.0, 540.0)
        .center()
        .visible(false)
        .build()?;
    let saved = window_geometry::load(&config_dir);
    let mut maximize = false;
    if let Some(saved) = saved {
        let areas: Vec<window_geometry::WorkArea> = window
            .available_monitors()
            .unwrap_or_default()
            .iter()
            .map(window_geometry::WorkArea::of)
            .collect();
        if let Some(placement) = window_geometry::clamp_restored(&saved, &areas) {
            // Move first: arriving on a monitor with another scale makes
            // Windows rescale the window, so it is sized once it is there.
            let _ = window.set_position(PhysicalPosition::new(placement.x, placement.y));
            let _ = window.set_size(PhysicalSize::new(placement.width, placement.height));
            maximize = placement.maximized;
        }
    }
    crate::webview_udf::install_default_data_dir(app, std::process::id());
    let shell = window.add_child(
        crate::webview_udf::apply(
            WebviewBuilder::new("mnemo2-shell", WebviewUrl::App("index.html".into())),
            "mnemo2-shell",
        ),
        PhysicalPosition::new(0, 0),
        window.inner_size()?,
    )?;
    shell.show()?;
    let resize_sink = shell.clone();
    let resize_worker = mnemo::thread_util::spawn_latest_wins(move |size: PhysicalSize<u32>| {
        let _ = resize_sink.set_size(size);
    });
    let geometry_saver = mnemo::thread_util::spawn_latest_wins({
        let dir = config_dir.clone();
        move |geometry: window_geometry::SavedGeometry| {
            if let Err(err) = window_geometry::save(&dir, &geometry) {
                eprintln!("mnemo2: could not save the window position: {err}");
            }
        }
    });
    let last = std::sync::Arc::new(std::sync::Mutex::new(saved));
    let geometry_window = window.clone();
    let hider = window.clone();
    let closer = app.clone();
    // The restored geometry was applied before the handler below existed,
    // so the Resized event it caused reached no one: push the window's
    // current size through the resize worker once more. The worker is not
    // Clone, so this has to happen before the handler takes ownership.
    resize_worker.submit(window.inner_size()?);
    window.on_window_event(move |event| {
        // Every move and resize is recorded; the saver coalesces to the
        // latest geometry.
        let record = || {
            let previous = *last.lock().unwrap();
            if let Some(next) = window_geometry::observe(&geometry_window, previous) {
                if Some(next) != previous {
                    *last.lock().unwrap() = Some(next);
                    geometry_saver.submit(next);
                }
            }
        };
        match event {
            tauri::WindowEvent::Resized(size) => {
                resize_worker.submit(*size);
                record();
            }
            tauri::WindowEvent::Moved(_) => record(),
            tauri::WindowEvent::CloseRequested { api, .. } => {
                // Closing follows the stored `[window] close` behaviour, read
                // live from the managed state so an Appearance save applies
                // without a restart. The default (`auto`) keeps today's rule:
                // a hidden-start Mnemo2 parks in the tray; a visible one
                // closes and exits.
                let live = closer.try_state::<window_settings::WindowBehavior>();
                let behavior = live
                    .as_ref()
                    .map(|state| state.close_behavior())
                    .unwrap_or_default();
                match window_settings::close_action(behavior, started_hidden, tray_ok) {
                    window_settings::CloseAction::HideToTray => {
                        api.prevent_close();
                        let _ = hider.hide();
                        // Say where the window went — once per run.
                        if live.is_some_and(|state| state.take_tray_notice()) {
                            show_tray_notice(&closer);
                        }
                    }
                    // Quit goes through the tray-quit path, so running
                    // workers still get their confirmation dialog.
                    window_settings::CloseAction::Quit => {
                        api.prevent_close();
                        request_quit(&closer);
                    }
                    window_settings::CloseAction::CloseNormally => {}
                }
            }
            _ => {}
        }
    });
    if !started_hidden {
        window.show()?;
        if maximize {
            let _ = window.maximize();
        }
    }
    Ok(())
}

/// The once-per-run OS notification that explains where a closed window
/// went. A failure is logged and ignored: the hide already happened, and
/// the tray's Quit menu carries the same way out.
fn show_tray_notice(app: &tauri::AppHandle) {
    use tauri_plugin_notification::NotificationExt as _;

    if let Err(error) = app
        .notification()
        .builder()
        .title("Mnemo2 is still running")
        .body(
            "It keeps running in the tray. Use Quit in the tray menu to exit, \
             or change this in Settings > Appearance.",
        )
        .show()
    {
        eprintln!("mnemo2: could not show the tray notice: {error}");
    }
}

const EXIT_RUNNING: u8 = 0;
const EXIT_SHUTTING_DOWN: u8 = 1;
const EXIT_READY: u8 = 2;
const SHUTDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone, Copy)]
#[repr(usize)]
enum ShutdownStep {
    Starting,
    SavingPreferences,
    StoppingRuntimes,
    ClosingBrowser,
}

struct ShutdownProgress(std::sync::atomic::AtomicUsize);

impl ShutdownProgress {
    fn new() -> Self {
        Self(std::sync::atomic::AtomicUsize::new(
            ShutdownStep::Starting as usize,
        ))
    }

    fn set(&self, step: ShutdownStep) {
        self.0
            .store(step as usize, std::sync::atomic::Ordering::Release);
    }

    fn pending_step(&self) -> &'static str {
        match self.0.load(std::sync::atomic::Ordering::Acquire) {
            step if step == ShutdownStep::SavingPreferences as usize => "saving preferences",
            step if step == ShutdownStep::StoppingRuntimes as usize => "stopping runtimes",
            step if step == ShutdownStep::ClosingBrowser as usize => "closing the browser",
            _ => "starting shutdown",
        }
    }
}

/// Run shutdown on the async runtime, leaving the event-loop thread free to
/// service WebView2 work. The exit callback always runs, even when a step
/// stalls or panics.
fn spawn_orderly_shutdown<F, E>(
    shutdown: F,
    exit: E,
    progress: std::sync::Arc<ShutdownProgress>,
    deadline: std::time::Duration,
) where
    F: std::future::Future<Output = ()> + Send + 'static,
    E: FnOnce() + Send + 'static,
{
    tauri::async_runtime::spawn(async move {
        let shutdown = tauri::async_runtime::spawn(shutdown);
        match tokio::time::timeout(deadline, shutdown).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                eprintln!(
                    "mnemo2: shutdown failed while {}: {error}; exiting anyway",
                    progress.pending_step()
                );
            }
            Err(_) => {
                eprintln!(
                    "mnemo2: shutdown deadline exceeded while {}; exiting anyway",
                    progress.pending_step()
                );
            }
        }
        exit();
    });
}

/// Build and run the Mnemo2 desktop host.
///
/// The bare window and its shell child are created explicitly so per-instance
/// WebView2 data directories are selected before either child exists.
pub fn run() {
    std::env::remove_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS");
    mnemo::app::install_panic_hook();
    let args = parse_args(std::env::args().skip(1));
    let state = ipc::Mnemo2State::default();
    state.set_startup_project(args.project.as_deref().and_then(|path| {
        match project::canonical_root(std::path::Path::new(path)) {
            Ok(root) => Some(root.to_string_lossy().into_owned()),
            Err(error) => {
                eprintln!("mnemo2: ignoring --project: {error}");
                None
            }
        }
    }));
    let hidden = args.hidden;
    let exit_phase = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(EXIT_RUNNING));
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(state)
        .manage(browser::BrowserController::default());
    #[cfg(feature = "auto-update")]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    builder
        .setup(move |app| {
            use tauri::Manager as _;

            // The tray comes first: whether it exists decides whether the
            // window may start hidden and hide on close.
            let tray_ok = match install_tray(app.handle()) {
                Ok(()) => true,
                Err(error) => {
                    eprintln!("mnemo2: could not create the tray icon: {error}");
                    false
                }
            };
            // The close behaviour is read live on every close; load it once
            // here into the managed state an Appearance save updates.
            let config_dir = mnemo::config::resolve_config_dir(None);
            app.manage(window_settings::WindowBehavior::new(
                window_settings::load_close_behavior(&config_dir),
            ));
            let started_hidden = starts_hidden(hidden, tray_ok);
            install_shell(app.handle(), started_hidden, tray_ok, config_dir.clone())?;
            // The hang watchdog must own the main thread's id; setup runs on
            // the main thread.
            hang::start(app.handle());
            start_endpoint(app.handle());
            // The updater's state, its event channel and its background loop;
            // the first check runs FIRST_CHECK_DELAY from now.
            {
                use tauri::{Emitter as _, Manager as _};
                let emitter = app.handle().clone();
                app.manage(std::sync::Arc::new(updates::UpdateService::new(
                    updates::initial_state(),
                    move |state| {
                        let _ = emitter.emit(updates::UPDATE_STATE_CHANNEL, state);
                    },
                )));
                updates::start(app.handle().clone());
            }
            // Ship the Claude Code plugin and its helper into <config>, off the
            // main thread so a slow disk never delays the window.
            let plugin_config = config_dir.clone();
            std::thread::spawn(move || match std::env::current_exe() {
                Ok(exe) => match claude_code::install_bundled(&plugin_config, &exe) {
                    Ok(report) => {
                        if report.helper_found && report.helper_updated {
                            eprintln!(
                                "mnemo2: updated the Claude Code helper in {}",
                                report.plugin_dir.display()
                            );
                        }
                    }
                    Err(error) => {
                        eprintln!("mnemo2: could not install the Claude Code plugin: {error}")
                    }
                },
                Err(error) => {
                    eprintln!("mnemo2: could not install the Claude Code plugin: {error}")
                }
            });
            // Remove the retired Laya classifier's files once, off the main thread
            // (plan d834ee41). The managed runtime lived under the machine-global
            // home, the run leases under the resolved config dir; clean both when
            // MNEMO_HOME makes them differ.
            let mut cleanup_roots = vec![config_dir.clone()];
            if let Some(home) = mnemo::training_log_dir().parent().and_then(|laya| laya.parent()) {
                if home != config_dir.as_path() {
                    cleanup_roots.push(home.to_path_buf());
                }
            }
            std::thread::spawn(move || {
                let removed: usize = cleanup_roots
                    .iter()
                    .map(|root| laya_cleanup::cleanup_laya_artifacts(root))
                    .sum();
                if removed > 0 {
                    eprintln!("mnemo2: removed {removed} leftover classifier files");
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            mnemo2_host_ping,
            graph::graph_status,
            graph::graph_refresh,
            graph::graph_search,
            graph::graph_neighbourhood,
            graph::graph_impact,
            graph::graph_top,
            graph::graph_context,
            graph_overview::graph_overview,
            ipc::mnemo2_startup_project,
            ipc::external_lead_status,
            ipc::external_open_failed,
            ipc::lead_open,
            ipc::laya_learnings_offers,
            ipc::laya_learnings_decide,
            routing_settings::routing_settings_status,
            routing_settings::routing_log_summary,
            routing_settings::tiers_top_control_status,
            routing_settings::save_tiers_top_control,
            specs_settings::specs_status,
            specs_settings::read_capability_spec,
            specs_settings::list_schemas,
            specs_settings::set_active_schema,
            specs_settings::add_schema,
            specs_settings::fork_schema,
            specs_settings::read_artifacts,
            specs_settings::save_artifact,
            specs_settings::read_config,
            specs_settings::save_config,
            specs_settings::plan_preview,
            specs_settings::run_openspec_validate,
            safety_settings::safety_settings_get,
            safety_settings::save_safety_mode,
            safety_settings::save_safety_rules,
            safety_settings::save_git_approval,
            safety_settings::save_key_storage,
            mcp_settings::mcp_settings_get,
            mcp_settings::mcp_settings_save,
            mcp_settings::mcp_settings_test,
            claude_code::claude_code_status,
            claude_code::claude_code_connect,
            updates::update_state,
            updates::update_check,
            updates::update_restart,
            appearance_settings::appearance_settings_get,
            appearance_settings::appearance_settings_save,
            ipc::lead_snapshot,
            ipc::indexing_snapshot,
            ipc::lead_prompt,
            ipc::lead_interrupt,
            ipc::lead_compact,
            ipc::lead_set_model,
            ipc::lead_new,
            ipc::lead_approve,
            ipc::lead_answer,
            ipc::lead_close,
            ipc::team_snapshot,
            ipc::worker_hosts_list,
            ipc::worker_hosts_pair,
            ipc::worker_hosts_revoke,
            ipc::worker_hosts_link,
            ipc::worker_hosts_unlink,
            ipc::board_snapshot,
            ipc::board_plan_document,
            backlog::backlog_items,
            backlog::backlog_add,
            backlog::backlog_edit,
            backlog::backlog_remove,
            backlog::backlog_reorder,
            backlog::backlog_set_deferred,
            backlog::backlog_set_done,
            backlog::backlog_clear_finished,
            quality::quality_report,
            backlog::plan_this,
            ipc::settings_endpoints,
            ipc::settings_upsert_endpoint,
            ipc::settings_remove_endpoint,
            ipc::settings_set_api_key,
            ipc::settings_test_endpoint,
            ipc::settings_list_provider_models,
            ipc::settings_endpoint_usage,
            ipc::settings_tiers,
            ipc::settings_save_tiers,
            model_settings::model_settings_get,
            model_settings::model_settings_save,
            model_settings::embedding_install,
            model_settings::models_host_status,
            ipc::team_dispatch,
            ipc::team_audit_dispatch,
            ipc::team_message,
            ipc::team_pause,
            ipc::team_interrupt,
            ipc::team_stop,
            ipc::team_resume,
            ipc::team_set_model,
            ipc::team_compact,
            ipc::team_review,
            ipc::team_record_check,
            ipc::team_resolve_finding,
            ipc::team_review_fix,
            ipc::team_route_fix,
            ipc::team_merge,
            ipc::team_revert_merge,
            ipc::team_stop_all,
            ipc::team_set_slots,
            ipc::team_set_finished_kept,
            ipc::team_delete_preview,
            ipc::team_delete,
            ipc::team_messages,
            ipc::instances_list,
            ipc::instance_show,
            ipc::project_list,
            ipc::project_add,
            ipc::project_create,
            ipc::project_pick_folder,
            ipc::project_attach,
            ipc::project_cleanup,
            ipc::workbench_diff,
            ipc::workbench_screenshot,
            ipc::workbench_tool_image,
            ipc::workbench_preferences,
            ipc::workbench_preferences_set,
            files_view::files_list,
            files_view::files_read,
            files_view::files_find,
            trace_view::trace_list,
            trace_view::trace_detail,
            trace_view::trace_settings,
            trace_view::trace_set_log_bodies,
            trace_view::trace_clear_live,
            trace_view::trace_delete_history,
            trace_view::trace_export,
            trace_view::trace_reveal_export,
            trace_view::trace_steering_stats,
            git_view::git_overview,
            git_view::git_move_main,
            browser::browser_supported,
            browser::browser_snapshot,
            browser::browser_ensure,
            browser::browser_navigate,
            browser::browser_history,
            browser::browser_reload,
            browser::browser_set_rect,
            browser::browser_set_visible,
            browser::browser_overlay,
            browser::browser_close,
            browser::browser_open_external,
            insights::insights_cost,
            insights::insights_savings,
            memory_view::memory_list,
            memory_view::memory_search,
            memory_view::memory_read,
            memory_view::memory_backlinks,
            memory_view::memory_overview,
            memory_view::memory_recall_test,
            memory_maintenance::memory_cleanup,
            memory_maintenance::memory_rebuild_search,
            memory_maintenance::memory_rebuild_index,
            ui_log::ui_log,
        ])
        .build(tauri::generate_context!("mnemo2-app/tauri.conf.json"))
        .expect("failed to build the Mnemo2 desktop host")
        .run(move |app, event| {
            if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
                use std::sync::atomic::Ordering;

                if exit_phase.load(Ordering::Acquire) == EXIT_READY {
                    return;
                }
                api.prevent_exit();
                if exit_phase
                    .compare_exchange(
                        EXIT_RUNNING,
                        EXIT_SHUTTING_DOWN,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_err()
                {
                    return;
                }

                // The exit is the app working as intended: stop the hang
                // watchdog before the shutdown begins, so the teardown is
                // never reported as a freeze.
                hang::stop();

                let shutdown_app = app.clone();
                let progress = std::sync::Arc::new(ShutdownProgress::new());
                let shutdown_progress = progress.clone();
                let shutdown = async move {
                    use tauri::Manager as _;

                    let state = shutdown_app.state::<ipc::Mnemo2State>();
                    let browser = shutdown_app.state::<browser::BrowserController>();
                    // Stop advertising this instance before tearing the project down.
                    state.shutdown_endpoint();
                    shutdown_progress.set(ShutdownStep::SavingPreferences);
                    if let Ok(owner) = ipc::state_owner(&shutdown_app) {
                        let _ = state.save_cached_preferences(&owner).await;
                    }
                    shutdown_progress.set(ShutdownStep::StoppingRuntimes);
                    state.shutdown().await;
                    shutdown_progress.set(ShutdownStep::ClosingBrowser);
                    let _ = browser.close().await;
                };
                let exit_app = app.clone();
                let exit_phase = exit_phase.clone();
                spawn_orderly_shutdown(
                    shutdown,
                    move || {
                        exit_phase.store(EXIT_READY, Ordering::Release);
                        if updates::install_if_requested(&exit_app) {
                            return;
                        }
                        exit_app.exit(code.unwrap_or(0));
                    },
                    progress,
                    SHUTDOWN_DEADLINE,
                );
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> StartArgs {
        parse_args(list.iter().map(|arg| (*arg).to_string()))
    }

    #[test]
    fn start_args_read_hidden_and_project() {
        assert_eq!(args(&[]), StartArgs::default());
        assert_eq!(
            args(&["--hidden"]),
            StartArgs {
                hidden: true,
                project: None
            }
        );
        assert_eq!(
            args(&["--hidden", "--project", "C:\\work\\app"]),
            StartArgs {
                hidden: true,
                project: Some("C:\\work\\app".into())
            }
        );
        assert_eq!(args(&["--project=/p/q"]).project.as_deref(), Some("/p/q"));
        // The last --project wins; unknown flags and a bare --project are fine.
        assert_eq!(
            args(&["--project", "a", "--other", "--project", "b"]).project.as_deref(),
            Some("b")
        );
        assert_eq!(args(&["--project"]).project, None);
        assert_eq!(args(&["--project="]).project, None);
    }

    #[test]
    fn a_hidden_start_needs_a_tray_to_come_back_from() {
        assert!(starts_hidden(true, true), "hidden with a tray: hide and live in the tray");
        // Without a tray the window is shown and closing really closes it.
        assert!(!starts_hidden(true, false), "no tray: stay visible, do not hide on close");
        assert!(!starts_hidden(false, true));
        assert!(!starts_hidden(false, false));
    }

    #[test]
    fn the_tray_worker_line_counts_running_workers() {
        assert_eq!(workers_label(0), "Workers: 0 running");
        assert_eq!(workers_label(3), "Workers: 3 running");
    }

    #[test]
    fn orderly_shutdown_leaves_the_event_loop_thread_free() {
        let (main_tx, main_rx) = std::sync::mpsc::channel::<tokio::sync::oneshot::Sender<()>>();
        let (exit_tx, exit_rx) = std::sync::mpsc::channel();
        let progress = std::sync::Arc::new(ShutdownProgress::new());
        let shutdown_progress = progress.clone();
        spawn_orderly_shutdown(
            async move {
                shutdown_progress.set(ShutdownStep::ClosingBrowser);
                let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                main_tx.send(done_tx).expect("request main-thread work");
                done_rx.await.expect("main-thread work completes");
            },
            move || exit_tx.send(()).expect("report exit"),
            progress,
            std::time::Duration::from_secs(2),
        );

        // This models WebView2 close: it can finish only while the thread that
        // requested shutdown is still servicing event-loop work.
        let done = main_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("shutdown runs without blocking the event-loop thread");
        done.send(()).expect("finish main-thread work");
        exit_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("shutdown proceeds to exit");
    }

    #[test]
    fn stalled_shutdown_exits_after_the_deadline() {
        let (exit_tx, exit_rx) = std::sync::mpsc::channel();
        let progress = std::sync::Arc::new(ShutdownProgress::new());
        progress.set(ShutdownStep::StoppingRuntimes);
        spawn_orderly_shutdown(
            std::future::pending(),
            move || exit_tx.send(()).expect("report exit"),
            progress.clone(),
            std::time::Duration::from_millis(20),
        );

        exit_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("a pending shutdown step cannot prevent exit");
        assert_eq!(progress.pending_step(), "stopping runtimes");
    }

    #[test]
    fn panicking_shutdown_step_still_exits() {
        let (exit_tx, exit_rx) = std::sync::mpsc::channel();
        let progress = std::sync::Arc::new(ShutdownProgress::new());
        let shutdown_progress = progress.clone();
        spawn_orderly_shutdown(
            async move {
                shutdown_progress.set(ShutdownStep::ClosingBrowser);
                panic!("simulated browser close panic");
            },
            move || exit_tx.send(()).expect("report exit"),
            progress.clone(),
            std::time::Duration::from_secs(2),
        );

        exit_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("a panicking shutdown step cannot prevent exit");
        assert_eq!(progress.pending_step(), "closing the browser");
    }

    /// The native shell must compile with Mnemo2's own Tauri identity. Two apps
    /// that share an identity also share their WebView2 user-data folder, which
    /// deadlocks the second process before its webview initializes.
    #[test]
    fn context_uses_mnemo2_identifier() {
        let context: tauri::Context<tauri::Wry> =
            tauri::generate_context!("mnemo2-app/tauri.conf.json", test = true);
        assert_eq!(context.config().identifier, "com.mnemo.mnemo2");
    }

    /// Library tests need the same COMCTL32 v6 manifest as desktop binaries.
    #[test]
    fn library_tests_link_tauri_resource_manifest() {
        let build_script = include_str!("../../build.rs");
        assert!(build_script.contains("cargo:rustc-link-arg-tests="));
        assert!(build_script.contains("resource.lib"));
    }

    /// The Tauri commands `generate_handler!` registers, by bare name.
    ///
    /// Reads the real registration out of this file: everything between the
    /// first `generate_handler![` and the first `]` after it; entries are
    /// comma-separated, `//` comments are stripped first, and only the last
    /// `::` path segment survives (`graph::graph_status` -> `graph_status`).
    fn registered_commands(source: &str) -> Vec<String> {
        let Some(start) = source.find("generate_handler![") else {
            return Vec::new();
        };
        let body = &source[start + "generate_handler![".len()..];
        let Some(end) = body.find(']') else {
            return Vec::new();
        };
        body[..end]
            .split(',')
            .filter_map(|piece| {
                let piece = piece
                    .lines()
                    .map(|line| line.split("//").next().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(" ");
                let piece = piece.trim();
                if piece.is_empty() {
                    return None;
                }
                Some(piece.rsplit("::").next().unwrap_or(piece).to_string())
            })
            .collect()
    }

    /// The command names a TypeScript or Svelte source passes to `invoke`.
    ///
    /// Only a literal argument counts: `invoke[<T>]( "<name>" ...)`, where the
    /// string opens right after the parenthesis (whitespace and newlines are
    /// fine) and closes with the same quote character. That skips plugin calls
    /// (`invoke("plugin:...")`), dynamic arguments (`invoke(command)`) and
    /// lookalikes (`reinvoke(...)`).
    fn invoked_commands(source: &str) -> Vec<String> {
        let mut names = Vec::new();
        for (at, _) in source.match_indices("invoke") {
            // `reinvoke(` and `useInvoke2` are not calls; `bindings.invoke`
            // and a bare `.invoke` are.
            if let Some(before) = source[..at].chars().next_back() {
                if before.is_alphanumeric() || before == '_' {
                    continue;
                }
            }
            let mut rest = source[at + "invoke".len()..].trim_start();
            // Skip a generic argument list, counting nesting; a `=>` arrow
            // (`invoke<() => void>`) must not close it early.
            if rest.starts_with('<') {
                let mut depth = 0usize;
                let mut closed = false;
                let mut previous: Option<char> = None;
                for (index, ch) in rest.char_indices() {
                    match ch {
                        '<' => depth += 1,
                        '>' if previous != Some('=') => {
                            depth -= 1;
                            if depth == 0 {
                                rest = &rest[index + ch.len_utf8()..];
                                closed = true;
                                break;
                            }
                        }
                        _ => {}
                    }
                    previous = Some(ch);
                }
                if !closed {
                    continue;
                }
                rest = rest.trim_start();
            }
            let Some(rest) = rest.strip_prefix('(') else {
                continue;
            };
            let rest = rest.trim_start();
            let Some(quote) = rest.chars().next() else {
                continue;
            };
            if quote != '"' && quote != '\'' && quote != '`' {
                continue;
            }
            let body = &rest[1..];
            let name_len = body
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .map(char::len_utf8)
                .sum::<usize>();
            if name_len == 0 {
                continue;
            }
            let name = &body[..name_len];
            if !body[name_len..].starts_with(quote) {
                continue;
            }
            names.push(name.to_string());
        }
        names
    }

    /// Every non-test `.ts`/`.svelte` file under `dir`, recursively.
    fn frontend_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<std::path::PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        paths.sort();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if path.is_dir() {
                if name != "node_modules" {
                    frontend_sources(&path, out);
                }
                continue;
            }
            if name.ends_with(".test.ts") || name.ends_with(".d.ts") {
                continue;
            }
            if name.ends_with(".ts") || name.ends_with(".svelte") {
                out.push(path);
            }
        }
    }

    /// Every command the frontend calls by string must be registered in the
    /// `generate_handler!` list above; a Rust-side rename that misses a caller
    /// only fails at runtime otherwise.
    #[test]
    fn every_frontend_invoke_string_is_a_registered_command() {
        let registered: std::collections::BTreeSet<String> =
            registered_commands(include_str!("mod.rs")).into_iter().collect();
        assert!(
            registered.len() >= 100,
            "found only {} registered commands - did the generate_handler list move?",
            registered.len()
        );

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mnemo2/src");
        let mut files = Vec::new();
        frontend_sources(&root, &mut files);
        let mut invoked: Vec<(String, String)> = Vec::new();
        for file in &files {
            let source = std::fs::read_to_string(file)
                .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
            let relative = file
                .strip_prefix(&root)
                .unwrap_or(file)
                .to_string_lossy()
                .replace('\\', "/");
            for name in invoked_commands(&source) {
                invoked.push((relative.clone(), name));
            }
        }

        let distinct: std::collections::BTreeSet<&String> =
            invoked.iter().map(|(_, name)| name).collect();
        assert!(
            distinct.len() >= 100,
            "found only {} frontend invoke strings - did the call shape change?",
            distinct.len()
        );

        let mut missing: Vec<String> = invoked
            .iter()
            .filter(|(_, name)| !registered.contains(name))
            .map(|(file, name)| format!("{file}: {name}"))
            .collect();
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "frontend invoke strings with no registered Tauri command (renamed or removed in Rust?):\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn registered_commands_reads_paths_and_comments() {
        // Never spell the real macro text in one literal: the test above reads
        // this very file and takes the FIRST registration it finds.
        let fixture = concat!(
            "tauri::generate_handler",
            "![\n",
            "            module::one,\n",
            "            // a comment line,\n",
            "            two,\n",
            "]"
        );
        assert_eq!(registered_commands(fixture), vec!["one", "two"]);
    }

    #[test]
    fn invoked_commands_reads_every_call_shape() {
        let fixture = concat!(
            "const items = await bindings.invoke<BacklogItem[]>(\"backlog_items\");\n",
            "const spec = await invoke<string | null>(\"read_capability_spec\", { capability });\n",
            "await store\n",
            "  .invoke<void>(\n",
            "    \"lead_prompt\",\n",
            "    {}\n",
            "  );\n",
            "const single = await invoke<Record<string, number>>('single_quoted');\n",
            "const arrow = await invoke<() => void>(\"arrow_generic\");\n",
            "await invoke(\"plugin:dialog|open\", { options });\n",
            "await invoke(command, args);\n",
            "await reinvoke(\"nope\");\n",
        );
        assert_eq!(
            invoked_commands(fixture),
            vec![
                "backlog_items",
                "read_capability_spec",
                "lead_prompt",
                "single_quoted",
                "arrow_generic",
            ]
        );
    }

    #[test]
    fn frontend_sources_skip_tests_and_declarations() {
        let root = tempfile::tempdir().expect("temp dir");
        for path in [
            "a.ts",
            "a.test.ts",
            "b.d.ts",
            "c.svelte",
            "node_modules/x.ts",
            "sub/d.ts",
        ] {
            let file = root.path().join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("create dir");
            std::fs::write(&file, "").expect("write file");
        }

        let mut found = Vec::new();
        frontend_sources(root.path(), &mut found);
        let found: Vec<String> = found
            .iter()
            .map(|path| {
                path.strip_prefix(root.path())
                    .expect("relative")
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(found, vec!["a.ts", "c.svelte", "sub/d.ts"]);
    }

    #[test]
    fn window_title_without_a_project_is_the_app_name() {
        assert_eq!(window_title(None), "Mnemo2");
    }

    #[test]
    fn window_title_names_the_open_project_folder() {
        #[cfg(windows)]
        assert_eq!(
            window_title(Some(std::path::Path::new(r"C:\FactoryGame"))),
            r"Mnemo2 - C:\FactoryGame"
        );
        assert_eq!(
            window_title(Some(std::path::Path::new("/work/app"))),
            "Mnemo2 - /work/app"
        );
    }

}
