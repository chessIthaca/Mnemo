// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

// Does an Ollama cloud model cache prompts, and are Mnemo's own requests
// cacheable? Answers "is caching off for this model" versus "something Mnemo
// sends breaks caching".
//
//   node scripts/probe-ollama-cache.mjs [--model ergo] [--baseline deepseek-v4.1-flash]
//                                       [--traces <project>/.coding/logs/traces.jsonl] [--stream]
//
// --stream sends every request streamed, the way Mnemo does, and reads the
// usage from the final chunk. --lifetime repeats one prompt after growing
// waits to measure how long the cache lasts. --diff makes no requests: it
// shows where consecutive captured requests of one worker differ.
//
// Three tests per model, each request capped at 16 output tokens:
//   1. synthetic: one ~25k-token prompt sent twice. The second must report
//      cached tokens if the server caches the model at all.
//   2. synthetic, longer: the same prompt plus one more exchange. Shows that
//      a prefix is reused, which is how an agent conversation grows.
//   3. Mnemo replay (tested model only): the newest request Mnemo captured for
//      that model in traces.jsonl, sent twice unchanged.
//
// The key is read from ~/.mnemo/keys.toml ([Ollama] api_key) and never printed.
// Exit code: 0 when a verdict was reached, 1 on a setup or HTTP error.

import fs from "fs";
import os from "os";
import path from "path";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
};
const model = opt("model", "ergo");
const baseline = opt("baseline", "deepseek-v4.1-flash");
const tracesPath = opt("traces", "D:/repos/FactoryGame/.coding/logs/traces.jsonl");
const stream = args.includes("--stream");
const baseUrl = "https://ollama.com/v1/chat/completions";

function fail(message) {
  console.error(`probe-ollama-cache: ${message}`);
  process.exit(1);
}

function readKey() {
  const file = path.join(os.homedir(), ".mnemo", "keys.toml");
  let text;
  try {
    text = fs.readFileSync(file, "utf8");
  } catch {
    fail(`cannot read ${file}`);
  }
  const section = /\[Ollama\]([\s\S]*?)(?:\n\[|$)/.exec(text)?.[1] ?? text;
  const key = /api_key\s*=\s*"([^"]+)"/.exec(section)?.[1];
  if (!key) fail(`no [Ollama] api_key in ${file}`);
  return key;
}

// --diff: offline, no requests. For consecutive captured requests from the
// same worker and model, print where each first differs from the one before:
// the tools list, a message index and character, or "appended only" (a pure
// prefix extension, which the cache can reuse). Needs every request captured:
// tick "Log to file" in that project's Trace tab, let a worker run a few
// turns, then point --traces at the project's traces.jsonl (or
// traces-history.jsonl).
if (args.includes("--diff")) {
  const rows = [];
  for (const file of [tracesPath, tracesPath.replace(/traces\.jsonl$/, "traces-history.jsonl")]) {
    let text = "";
    try {
      text = fs.readFileSync(file, "utf8");
    } catch {
      continue;
    }
    for (const line of text.split("\n")) {
      if (!line.includes(`"model":"${model}"`) || !line.includes("request_json")) continue;
      try {
        const r = JSON.parse(line);
        const req = typeof r.request_json === "string" ? JSON.parse(r.request_json) : r.request_json;
        if (req && Array.isArray(req.messages) && !r.request_truncated) rows.push({ r, req });
      } catch {}
    }
  }
  const seen = new Set();
  const unique = rows.filter(({ r }) => !seen.has(r.ts_ms) && seen.add(r.ts_ms)).sort((a, b) => a.r.ts_ms - b.r.ts_ms);
  const byWorker = {};
  for (const row of unique) (byWorker[row.r.attribution?.worker_id ?? "?"] ??= []).push(row);
  const firstDiff = (a, b) => {
    let i = 0;
    while (i < a.length && a[i] === b[i]) i++;
    return i;
  };
  let pairs = 0;
  for (const [worker, list] of Object.entries(byWorker)) {
    for (let k = 1; k < list.length; k++) {
      const prev = list[k - 1].req;
      const next = list[k].req;
      const cached = list[k].r.usage?.cached ?? "?";
      const gap = ((list[k].r.ts_ms - list[k - 1].r.ts_ms) / 1000).toFixed(1);
      let where;
      if (JSON.stringify(prev.tools) !== JSON.stringify(next.tools)) {
        where = "tools list changed";
      } else {
        const n = Math.min(prev.messages.length, next.messages.length);
        let i = 0;
        while (i < n && JSON.stringify(prev.messages[i]) === JSON.stringify(next.messages[i])) i++;
        if (i === prev.messages.length) {
          where = "appended only";
        } else {
          const a = JSON.stringify(prev.messages[i]);
          const b = JSON.stringify(next.messages[i] ?? null);
          const at = firstDiff(a, b);
          const tail = prev.messages.length - i;
          where =
            `message ${i}/${prev.messages.length} (${prev.messages[i].role}, ${tail} from the end) at char ${at}\n` +
            `      was: ${a.slice(Math.max(0, at - 60), at + 100)}\n` +
            `      now: ${b.slice(Math.max(0, at - 60), at + 100)}`;
        }
      }
      console.log(`${worker} +${gap}s cached ${cached}: ${where}`);
      pairs++;
    }
  }
  if (pairs === 0) {
    console.log(
      `no consecutive ${model} requests from one worker in ${tracesPath}. Tick "Log to file" in the ` +
        "project's Trace tab, let a worker run a few turns, and try again.",
    );
  }
  process.exit(0);
}

const key = readKey();

/** Send one request (streamed with --stream); returns { prompt, cached } or throws. */
async function send(body) {
  const { stream_options, ...rest } = body;
  const payload = stream
    ? { ...rest, stream: true, stream_options: { include_usage: true }, max_completion_tokens: 16 }
    : { ...rest, stream: false, max_completion_tokens: 16 };
  const response = await fetch(baseUrl, {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${key}` },
    body: JSON.stringify(payload),
  });
  const text = await response.text();
  if (!response.ok) throw new Error(`HTTP ${response.status}: ${text.slice(0, 200)}`);
  let usage = {};
  if (stream) {
    for (const line of text.split("\n")) {
      const data = line.startsWith("data:") ? line.slice(5).trim() : "";
      if (!data || data === "[DONE]") continue;
      try {
        const chunk = JSON.parse(data);
        if (chunk.usage) usage = chunk.usage;
      } catch {}
    }
  } else {
    usage = JSON.parse(text).usage ?? {};
  }
  const details = usage.prompt_tokens_details;
  return {
    prompt: usage.prompt_tokens ?? 0,
    // null means the server sent no cached-token field at all.
    cached: details && typeof details.cached_tokens === "number" ? details.cached_tokens : null,
  };
}

function show(label, r) {
  const cached = r.cached === null ? "no cached_tokens field" : `cached ${r.cached}`;
  console.log(`  ${label.padEnd(26)} prompt ${String(r.prompt).padStart(6)}  ${cached}`);
}

const filler = Array.from(
  { length: 1500 },
  (_, i) => `Line ${i}: the quick brown fox ${i * 7} jumps over lazy dog ${i * 13}.`,
).join("\n");
// A per-run nonce keeps an earlier run's cache from answering this one.
const nonce = `probe ${Date.now()}`;
const system = { role: "system", content: `You are terse (${nonce}). Reference text follows.\n${filler}` };
const short = [system, { role: "user", content: "Say ok." }];
const longer = [...short, { role: "assistant", content: "ok" }, { role: "user", content: "Say ok again." }];

async function synthetic(name) {
  console.log(`${name}${stream ? " (streamed)" : ""}`);
  const a1 = await send({ model: name, messages: short });
  show("synthetic, first", a1);
  const a2 = await send({ model: name, messages: short });
  show("synthetic, same again", a2);
  const b = await send({ model: name, messages: longer });
  show("synthetic, one turn longer", b);
  return { a2, b };
}

function newestCapturedRequest(name) {
  let text;
  try {
    text = fs.readFileSync(tracesPath, "utf8");
  } catch {
    return null;
  }
  const lines = text.split("\n").filter((l) => l.includes(`"model":"${name}"`) && l.includes("request_json"));
  if (lines.length === 0) return null;
  const record = JSON.parse(lines[lines.length - 1]);
  const request = typeof record.request_json === "string" ? JSON.parse(record.request_json) : record.request_json;
  if (!request || !Array.isArray(request.messages)) return null;
  const { stream_options, ...rest } = request;
  return rest;
}

const hit = (r) => r.cached !== null && r.cached > 0;

// --pair: replay two consecutive captured requests of one worker (the oldest
// pair in --traces) as a prime then a follow-up, in variants, to find which
// part of Mnemo's request layout stops the cache:
//   as sent          exactly what Mnemo sent
//   no trailing sys  both without the system messages after the last
//                    non-system message (recalled memories, context footer)
//   no reasoning     both with the assistant `reasoning` fields removed
//   both             both changes
// Each variant gets its own nonce in the first system message, so one
// variant's cache can't answer another's.
if (args.includes("--pair")) {
  const rows = [];
  for (const line of fs.readFileSync(tracesPath, "utf8").split("\n")) {
    if (!line.includes(`"model":"${model}"`) || !line.includes("request_json")) continue;
    try {
      const r = JSON.parse(line);
      const req = typeof r.request_json === "string" ? JSON.parse(r.request_json) : r.request_json;
      if (req && Array.isArray(req.messages) && !r.request_truncated) rows.push({ r, req });
    } catch {}
  }
  rows.sort((a, b) => a.r.ts_ms - b.r.ts_ms);
  let pair = null;
  for (let k = 1; k < rows.length && !pair; k++) {
    const a = rows[k - 1];
    const b = rows[k];
    if (a.r.attribution?.worker_id === b.r.attribution?.worker_id && JSON.stringify(a.req.tools) === JSON.stringify(b.req.tools)) {
      pair = [a.req, b.req];
    }
  }
  if (!pair) fail(`no consecutive ${model} pair from one worker in ${tracesPath}`);
  const dropTrailingSystem = (messages) => {
    let end = messages.length;
    while (end > 0 && messages[end - 1].role === "system") end--;
    return messages.slice(0, end);
  };
  const dropReasoning = (messages) =>
    messages.map((m) => {
      if (m.role !== "assistant") return m;
      const { reasoning, reasoning_content, ...rest } = m;
      return rest;
    });
  // The fix candidates: keep the trailing notes' text, change only their role
  // or placement.
  const trailingAsUser = (messages) => {
    const body = dropTrailingSystem(messages);
    const notes = messages.slice(body.length).map((m) => m.content).join("\n\n");
    return notes ? [...body, { role: "user", content: notes }] : body;
  };
  const trailingFolded = (messages) => {
    const body = dropTrailingSystem(messages);
    const notes = messages.slice(body.length).map((m) => m.content).join("\n\n");
    if (!notes || body.length === 0) return body;
    const last = body[body.length - 1];
    const content = typeof last.content === "string" && last.content ? `${last.content}\n\n${notes}` : notes;
    return [...body.slice(0, -1), { ...last, content }];
  };
  const only = args.includes("--fix-variants");
  const variants = only
    ? { "as sent": (m) => m, "notes as user": trailingAsUser, "notes folded": trailingFolded }
    : {
        "as sent": (m) => m,
        "no trailing sys": dropTrailingSystem,
        "no reasoning": dropReasoning,
        both: (m) => dropReasoning(dropTrailingSystem(m)),
        "notes as user": trailingAsUser,
        "notes folded": trailingFolded,
      };
  console.log(`${model} consecutive pair (${pair[0].messages.length} -> ${pair[1].messages.length} messages)${stream ? " streamed" : ""}`);
  try {
    for (const [name, shape] of Object.entries(variants)) {
      const nonce = `pair ${name} ${Date.now()}`;
      const build = (req) => {
        const messages = shape(req.messages).map((m, i) =>
          i === 0 ? { ...m, content: `${m.content}\n(${nonce})` } : m,
        );
        return { ...req, messages };
      };
      const first = await send(build(pair[0]));
      const second = await send(build(pair[1]));
      show(`${name}: prime`, first);
      show(`${name}: next turn`, second);
    }
  } catch (error) {
    fail(error.message);
  }
  process.exit(0);
}

// --lifetime: how long the model's cache survives. A fresh prompt is primed,
// then repeated after each wait; a miss after a wait means the cache had
// already been dropped (or the request landed on another server).
if (args.includes("--lifetime")) {
  const waits = [5, 15, 30, 60, 120];
  const messages = [
    { role: "system", content: `You are terse (lifetime ${Date.now()}). Reference text follows.\n${filler}` },
    { role: "user", content: "Say ok." },
  ];
  console.log(`${model} cache lifetime${stream ? " (streamed)" : ""}`);
  try {
    show("primed", await send({ model, messages }));
    for (const seconds of waits) {
      await new Promise((resolve) => setTimeout(resolve, seconds * 1000));
      show(`after ${seconds} s`, await send({ model, messages }));
    }
  } catch (error) {
    fail(error.message);
  }
  process.exit(0);
}

try {
  const tested = await synthetic(model);
  const base = await synthetic(baseline);

  let replay = null;
  let replayGrown = null;
  const captured = newestCapturedRequest(model);
  console.log(`${model}, Mnemo's captured request`);
  if (!captured) {
    console.log(`  no captured ${model} request with request_json in ${tracesPath}`);
  } else {
    const r1 = await send(captured);
    show("replay, first", r1);
    replay = await send(captured);
    show("replay, same again", replay);
    // The next turn as Mnemo would send it: the same request with one more
    // assistant reply and tool-free user message appended.
    const grown = {
      ...captured,
      messages: [...captured.messages, { role: "assistant", content: "ok" }, { role: "user", content: "Continue." }],
    };
    replayGrown = await send(grown);
    show("replay, one turn longer", replayGrown);
  }

  console.log("");
  if (!hit(base.a2)) {
    console.log(
      `Verdict: inconclusive. The baseline ${baseline} did not report a cache hit either, so this run ` +
        "can't tell a model problem from an account or endpoint one. Run again in a minute.",
    );
  } else if (tested.a2.cached === null) {
    console.log(`Verdict: Ollama sends no cached-token field for ${model} at all: cache reporting is off for it.`);
  } else if (!hit(tested.a2)) {
    console.log(
      `Verdict: Ollama does not cache ${model}. An identical prompt sent twice got no hit, while ${baseline} did. ` +
        "This is on Ollama's side, not Mnemo's.",
    );
  } else if (replay && !hit(replay)) {
    console.log(
      `Verdict: Ollama caches ${model}, but not Mnemo's request. Something in what Mnemo sends ` +
        "(tools, reasoning_effort, message shape) stops caching for this model.",
    );
  } else if (replayGrown && !hit(replayGrown)) {
    console.log(
      `Verdict: ${model} caches Mnemo's request when repeated, but not when it grows by a turn. ` +
        "Appending to Mnemo's conversation breaks the prefix match on Ollama's side.",
    );
  } else if (!hit(tested.b)) {
    console.log(
      `Verdict: ${model} caches only exact repeats, not a shared prefix. A growing agent conversation ` +
        "never reuses the cache, which matches the zero hits in Mnemo's traces.",
    );
  } else {
    console.log(
      `Verdict: ${model} caches here, both repeats and a growing prefix. The misses in Mnemo's traces ` +
        "come from how requests change between turns, or from load spreading requests across servers.",
    );
  }
} catch (error) {
  fail(error.message);
}
