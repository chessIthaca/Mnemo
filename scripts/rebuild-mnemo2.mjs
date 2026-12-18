// One-command rebuild of Mnemo2: ask every running Mnemo2 to quit, keep the
// `mnemo2-mcp` helper from starting one mid-build, then build and install.
//
// A running `mnemo2.exe` locks `target/release/mnemo2.exe` on Windows, so the
// release build fails with "Access is denied". Closing the window only hides
// it to the tray, and the next Mnemo tool call (or hook) makes the helper
// start a hidden Mnemo2 again. So `mnemo2-mcp quit` asks every instance that
// published a run file to leave, and `<config>/run/rebuilding` tells the
// helper that a spawn during the build has to wait.
//
// An instance that refuses, does not answer, or does not exit in time stops
// the script before the build with one plain line and exit code 1: nothing is
// ever killed.
//
// Mnemo is down for the whole rebuild, so it cannot report it. The script
// therefore mirrors what it prints into `~/.mnemo/logs/rebuild-mnemo2.log`
// (truncated on every run): the Claude Desktop output pane tails that file
// while Mnemo is gone. A log write error is reported once and never stops the
// rebuild.
//
// Usage: npm run rebuild:mnemo2 [-- --force]

import { spawn } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

/** The marker `instance.rs` `rebuild_in_progress` reads. */
export const MARKER_NAME = "rebuilding";

/** The native build this script wraps (package.json `build:mnemo2:native`). */
const BUILD_COMMAND = "npm run build:mnemo2:native";

const EXE = process.platform === "win32" ? ".exe" : "";

/** `<config>`: $MNEMO_HOME, else `~/.mnemo` (the helper's own rule). */
export function resolveConfigDir(env = process.env) {
  return env.MNEMO_HOME || join(homedir(), ".mnemo");
}

/** The installed helper whose `quit` command asks the instances to leave. */
export function helperPath(configDir) {
  return join(configDir, "bin", `mnemo2-mcp${EXE}`);
}

/** The marker that tells the helper a rebuild is in progress. */
export function markerPath(configDir) {
  return join(configDir, "run", MARKER_NAME);
}

/**
 * The rebuild log the Claude Desktop output pane reads while Mnemo is down:
 * `~/.mnemo/logs/rebuild-mnemo2.log`.
 */
export function rebuildLogPath() {
  return join(homedir(), ".mnemo", "logs", "rebuild-mnemo2.log");
}

/**
 * The rebuild log, open for one rebuild: the file is truncated and the
 * `started` line written at once, every later write is an append. A write
 * error goes to `error` once and is then ignored — a log failure must never
 * fail the rebuild.
 */
function openRebuildLog(file, startedAt, error) {
  let warned = false;
  // True while the next write starts a fresh line (the build's output may end
  // mid-line, and the script's own lines must still be whole lines).
  let atLineStart = true;
  const report = (failure) => {
    if (warned) return;
    warned = true;
    error(`rebuild:mnemo2: could not write ${file}: ${failure.message}`);
  };
  try {
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, `rebuild:mnemo2: started ${startedAt}\n`);
  } catch (failure) {
    report(failure);
  }
  return {
    /** Append one line the script itself prints. */
    line(text) {
      try {
        appendFileSync(file, `${atLineStart ? "" : "\n"}${text}\n`);
        atLineStart = true;
      } catch (failure) {
        report(failure);
      }
    },
    /** Append a chunk of the build's own output, byte for byte. */
    chunk(chunk) {
      try {
        appendFileSync(file, chunk);
        if (chunk.length > 0) atLineStart = chunk[chunk.length - 1] === 0x0a;
      } catch (failure) {
        report(failure);
      }
    },
  };
}

/**
 * Ask the installed helper to quit every instance: `mnemo2-mcp quit [--force]`.
 * Resolves with `{ status, stdout, stderr }` (`error` when the helper could
 * not be started), so the caller can report the helper's own line.
 */
function quitHelper(helper, args) {
  return new Promise((done) => {
    const child = spawn(helper, args, {
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
    });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", (error) => done({ status: 1, stdout, stderr, error }));
    child.on("close", (code, signal) => {
      done({ status: code ?? (signal ? 1 : 0), stdout, stderr });
    });
  });
}

/**
 * Run the native build with piped stdio: every chunk of its stdout and stderr
 * goes unchanged to ours through `sink.write(chunk, isStderr)` and to the
 * rebuild log; a build that cannot start is reported through `sink.warn`.
 * Resolves with its exit code (1 when it could not even start).
 */
function buildNative({ write, warn }) {
  return new Promise((done) => {
    const child = spawn(BUILD_COMMAND, { stdio: ["inherit", "pipe", "pipe"], shell: true });
    child.stdout.on("data", (chunk) => write(chunk));
    child.stderr.on("data", (chunk) => write(chunk, true));
    child.on("error", (error) => {
      warn(`rebuild:mnemo2: could not run ${BUILD_COMMAND}: ${error.message}`);
      done(1);
    });
    child.on("close", (code, signal) => {
      done(code ?? (signal ? 1 : 0));
    });
  });
}

/** The line a failed quit carries: the helper's own stderr, else what failed. */
function quitReason(result) {
  const stderr = typeof result.stderr === "string" ? result.stderr.trim() : "";
  if (stderr) return stderr;
  if (result.error) return result.error.message ?? String(result.error);
  return `mnemo2-mcp quit exited with code ${result.status ?? "unknown"}`;
}

/**
 * One rebuild: refuse when the helper is missing, write the marker, ask every
 * running Mnemo2 to quit, build, then remove the marker.
 *
 * Every side effect is injected for the tests: `runQuit(helper, args)`
 * resolves with `{ status, stdout, stderr }` (or throws), `runBuild(sink)`
 * resolves with the build's exit code and writes its output through
 * `sink.write(chunk, isStderr)` (the default `buildNative` pipes the real
 * build's stdout and stderr). What the script prints goes through `log` and
 * `error` and is mirrored into the rebuild log at `logFile`. Returns the
 * process exit code: 0 only when the build succeeded. Nothing here kills a
 * process.
 */
export async function rebuild({
  argv = process.argv.slice(2),
  configDir = resolveConfigDir(),
  runQuit = quitHelper,
  runBuild = buildNative,
  log = console.log,
  error = console.error,
  logFile = rebuildLogPath(),
  startedAt = new Date().toISOString(),
} = {}) {
  const file = openRebuildLog(logFile, startedAt, error);
  const say = (line) => {
    log(line);
    file.line(line);
  };
  const warn = (line) => {
    error(line);
    file.line(line);
  };
  const sink = {
    write(chunk, toStderr = false) {
      (toStderr ? process.stderr : process.stdout).write(chunk);
      file.chunk(chunk);
    },
    warn,
  };

  const run = async () => {
    const helper = helperPath(configDir);
    if (!existsSync(helper)) {
      warn(`rebuild:mnemo2: ${helper} not found; run npm run build:mnemo2:native once`);
      return 1;
    }
    const marker = markerPath(configDir);
    try {
      mkdirSync(join(configDir, "run"), { recursive: true });
      writeFileSync(marker, `${JSON.stringify({ pid: process.pid, started_ms: Date.now() })}\n`);
    } catch (failure) {
      warn(`rebuild:mnemo2: could not write ${marker}: ${failure.message}`);
      return 1;
    }
    const args = argv.includes("--force") ? ["quit", "--force"] : ["quit"];
    try {
      let quit;
      try {
        quit = await runQuit(helper, args);
      } catch (failure) {
        warn(`rebuild:mnemo2: quit failed — ${failure?.message ?? failure}`);
        return 1;
      }
      const said = typeof quit.stdout === "string" ? quit.stdout.trimEnd() : "";
      if (said) say(said);
      if (quit.status !== 0) {
        warn(`rebuild:mnemo2: quit failed — ${quitReason(quit)}`);
        return 1;
      }
      const status = await runBuild(sink);
      if (status !== 0) return Number.isInteger(status) ? status : 1;
      say("rebuild:mnemo2: done; the next Mnemo call or open_mission_control starts the new build");
      return 0;
    } finally {
      rmSync(marker, { force: true });
    }
  };

  const code = await run();
  file.line(code === 0 ? "rebuild:mnemo2: done" : `rebuild:mnemo2: failed (exit ${code})`);
  return code;
}

/** True when `node` was started with this file rather than importing it. */
function invokedDirectly() {
  if (process.argv[1] === undefined) return false;
  const self = fileURLToPath(import.meta.url);
  const entry = resolve(process.argv[1]);
  return process.platform === "win32"
    ? entry.toLowerCase() === self.toLowerCase()
    : entry === self;
}

if (invokedDirectly()) {
  const configDir = resolveConfigDir();
  // A Ctrl+C during the build must not leave the helper blocked: drop the
  // marker before exiting. `rebuild`'s `finally` covers every other path.
  const stop = (code) => () => {
    rmSync(markerPath(configDir), { force: true });
    process.exit(code);
  };
  process.once("SIGINT", stop(130));
  process.once("SIGTERM", stop(143));
  process.exitCode = await rebuild({ argv: process.argv.slice(2), configDir });
}
