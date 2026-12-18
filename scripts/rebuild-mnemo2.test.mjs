// Tests for scripts/rebuild-mnemo2.mjs. The quit command, the build, the
// logs and the rebuild log path are injected, so nothing here starts a helper,
// runs a build or touches ~/.mnemo/logs.

import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";

import {
  MARKER_NAME,
  helperPath,
  markerPath,
  rebuild,
  rebuildLogPath,
  resolveConfigDir,
} from "./rebuild-mnemo2.mjs";
import { testTmpRoot } from "./test-tmp.mjs";

// The config dirs stay in the checkout's target/tmp, not the system temp folder.
testTmpRoot();

/** A throwaway config dir, removed when the test ends. */
function tempConfig(t) {
  const dir = mkdtempSync(join(tmpdir(), "rebuild-mnemo2-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

/** Put a stand-in helper where the script expects the installed one. */
function installHelper(configDir) {
  mkdirSync(join(configDir, "bin"), { recursive: true });
  writeFileSync(helperPath(configDir), "");
}

/** The rebuild log a test writes inside its throwaway config dir. */
function tempLog(configDir) {
  return join(configDir, "logs", "rebuild-mnemo2.log");
}

/** The rebuild log's lines as they are on disk right now. */
function readLog(logFile) {
  return readFileSync(logFile, "utf8").trimEnd().split(/\r?\n/);
}

/** Collect what the script logs and errors. */
function capture() {
  const stdout = [];
  const stderr = [];
  return {
    stdout,
    stderr,
    log: (line) => stdout.push(String(line)),
    error: (line) => stderr.push(String(line)),
  };
}

/** The marker as it is on disk right now, or undefined. */
function readMarker(configDir) {
  const path = markerPath(configDir);
  return existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : undefined;
}

test("the config dir follows $MNEMO_HOME, else ~/.mnemo", () => {
  assert.equal(resolveConfigDir({ MNEMO_HOME: join("some", "home") }), join("some", "home"));
  assert.equal(resolveConfigDir({}), join(homedir(), ".mnemo"));
});

test("the rebuild log lives at ~/.mnemo/logs/rebuild-mnemo2.log", () => {
  assert.equal(rebuildLogPath(), join(homedir(), ".mnemo", "logs", "rebuild-mnemo2.log"));
});

test("a missing helper exits 1 without writing the marker or building", async (t) => {
  const configDir = tempConfig(t);
  const said = capture();
  const code = await rebuild({
    argv: [],
    configDir,
    logFile: tempLog(configDir),
    runQuit: () => assert.fail("quit must not run without an installed helper"),
    runBuild: () => assert.fail("the build must not run without an installed helper"),
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 1);
  assert.equal(readMarker(configDir), undefined);
  assert.deepEqual(said.stderr, [
    `rebuild:mnemo2: ${helperPath(configDir)} not found; run npm run build:mnemo2:native once`,
  ]);
});

test("a refused quit reports the helper's line, removes the marker and never builds", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  const logFile = tempLog(configDir);
  let built = false;
  const code = await rebuild({
    argv: [],
    configDir,
    logFile,
    runQuit: () => ({
      status: 1,
      stdout: "",
      stderr: "pid 1234: 2 worker(s) are running; rerun with --force to interrupt them\n",
    }),
    runBuild: () => {
      built = true;
      return 0;
    },
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 1);
  assert.equal(built, false);
  assert.equal(readMarker(configDir), undefined);
  assert.deepEqual(said.stderr, [
    "rebuild:mnemo2: quit failed — pid 1234: 2 worker(s) are running; rerun with --force to interrupt them",
  ]);
  const lines = readLog(logFile);
  assert.equal(lines[lines.length - 1], "rebuild:mnemo2: failed (exit 1)");
  assert.ok(
    lines.includes(
      "rebuild:mnemo2: quit failed — pid 1234: 2 worker(s) are running; rerun with --force to interrupt them",
    ),
  );
});

test("a successful quit builds with the marker in place and removes it afterwards", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  const markerWhileQuitting = [];
  const markerWhileBuilding = [];
  let askedHelper;
  let askedArgs;
  const code = await rebuild({
    argv: [],
    configDir,
    logFile: tempLog(configDir),
    runQuit: (helper, args) => {
      askedHelper = helper;
      askedArgs = args;
      markerWhileQuitting.push(readMarker(configDir));
      return { status: 0, stdout: "quit pid 1234 (C:\\Mnemo)\n", stderr: "" };
    },
    runBuild: () => {
      markerWhileBuilding.push(readMarker(configDir));
      return 0;
    },
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 0);
  assert.equal(askedHelper, helperPath(configDir));
  assert.deepEqual(askedArgs, ["quit"]);
  assert.equal(markerWhileQuitting.length, 1);
  assert.equal(markerWhileQuitting[0].pid, process.pid);
  assert.equal(typeof markerWhileQuitting[0].started_ms, "number");
  assert.deepEqual(markerWhileBuilding, [markerWhileQuitting[0]]);
  assert.equal(readMarker(configDir), undefined);
  assert.deepEqual(said.stdout, [
    "quit pid 1234 (C:\\Mnemo)",
    "rebuild:mnemo2: done; the next Mnemo call or open_mission_control starts the new build",
  ]);
  assert.deepEqual(said.stderr, []);
});

test("a failed build returns its exit code and still removes the marker", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  const code = await rebuild({
    argv: [],
    configDir,
    logFile: tempLog(configDir),
    runQuit: () => ({ status: 0, stdout: "", stderr: "" }),
    runBuild: () => 2,
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 2);
  assert.equal(readMarker(configDir), undefined);
  assert.deepEqual(said.stdout, []);
  assert.deepEqual(said.stderr, []);
});

test("--force is passed through to the quit helper", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  let askedArgs;
  const code = await rebuild({
    argv: ["--force"],
    configDir,
    logFile: tempLog(configDir),
    runQuit: (helper, args) => {
      askedArgs = args;
      return { status: 0, stdout: "", stderr: "" };
    },
    runBuild: () => 0,
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 0);
  assert.deepEqual(askedArgs, ["quit", "--force"]);
});

test("a quit helper that cannot be started is reported as a quit failure", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  let built = false;
  const code = await rebuild({
    argv: [],
    configDir,
    logFile: tempLog(configDir),
    runQuit: () => ({ status: 1, stdout: "", stderr: "", error: new Error("spawn EACCES") }),
    runBuild: () => {
      built = true;
      return 0;
    },
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 1);
  assert.equal(built, false);
  assert.equal(readMarker(configDir), undefined);
  assert.deepEqual(said.stderr, ["rebuild:mnemo2: quit failed — spawn EACCES"]);
});

test("the marker lives in <config>/run/rebuilding", () => {
  assert.equal(markerPath(join("some", "home")), join("some", "home", "run", MARKER_NAME));
  assert.equal(MARKER_NAME, "rebuilding");
});

test("writes the rebuild log with a started and a done line", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  const logFile = tempLog(configDir);
  // A log left over from an earlier rebuild must be truncated, not appended to.
  mkdirSync(dirname(logFile), { recursive: true });
  writeFileSync(logFile, "stale line from an earlier rebuild\n");
  const code = await rebuild({
    argv: [],
    configDir,
    logFile,
    runQuit: () => ({ status: 0, stdout: "quit pid 1234 (C:\\Mnemo)\n", stderr: "" }),
    runBuild: () => 0,
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 0);
  assert.deepEqual(said.stderr, []);
  const lines = readLog(logFile);
  assert.match(lines[0], /^rebuild:mnemo2: started \d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/);
  assert.ok(lines.includes("quit pid 1234 (C:\\Mnemo)"));
  assert.ok(
    lines.includes(
      "rebuild:mnemo2: done; the next Mnemo call or open_mission_control starts the new build",
    ),
  );
  assert.equal(lines[lines.length - 1], "rebuild:mnemo2: done");
  assert.ok(!lines.includes("stale line from an earlier rebuild"));
});

test("writes failed with the exit code when the build fails", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  const logFile = tempLog(configDir);
  const code = await rebuild({
    argv: [],
    configDir,
    logFile,
    runQuit: () => ({ status: 0, stdout: "", stderr: "" }),
    runBuild: () => 2,
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 2);
  const lines = readLog(logFile);
  assert.match(lines[0], /^rebuild:mnemo2: started /);
  assert.equal(lines[lines.length - 1], "rebuild:mnemo2: failed (exit 2)");
  assert.ok(!lines.includes("rebuild:mnemo2: done"));
});

test("the build's output goes to the console and into the log", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  const logFile = tempLog(configDir);
  const code = await rebuild({
    argv: [],
    configDir,
    logFile,
    runQuit: () => ({ status: 0, stdout: "", stderr: "" }),
    runBuild: (sink) => {
      sink.write("   Compiling mnemo v2.13.0\n");
      sink.write("warning: unused variable\n", true);
      return 0;
    },
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 0);
  assert.deepEqual(said.stderr, []);
  const lines = readLog(logFile);
  assert.ok(lines.includes("   Compiling mnemo v2.13.0"));
  assert.ok(lines.includes("warning: unused variable"));
  assert.equal(lines[lines.length - 1], "rebuild:mnemo2: done");
});

test("a log write error does not fail the rebuild", async (t) => {
  const configDir = tempConfig(t);
  installHelper(configDir);
  const said = capture();
  // A file where the log's folder should go: creating the log must fail.
  const blocked = join(configDir, "blocked");
  writeFileSync(blocked, "");
  const code = await rebuild({
    argv: [],
    configDir,
    logFile: join(blocked, "logs", "rebuild-mnemo2.log"),
    runQuit: () => ({ status: 0, stdout: "", stderr: "" }),
    runBuild: () => 0,
    log: said.log,
    error: said.error,
  });
  assert.equal(code, 0);
  assert.deepEqual(said.stdout, [
    "rebuild:mnemo2: done; the next Mnemo call or open_mission_control starts the new build",
  ]);
  assert.equal(said.stderr.length, 1);
  assert.match(said.stderr[0], /^rebuild:mnemo2: could not write /);
  assert.equal(readMarker(configDir), undefined);
});
