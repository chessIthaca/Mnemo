import { cleanup, render, screen } from "@testing-library/svelte";
import { describe, expect, it } from "vitest";
import type { TraceDetail, TraceRow } from "../lib/trace";
import TraceResponse from "./TraceResponse.svelte";

/**
 * TraceResponse — the Response tab of one traced request. These tests prove
 * what a reader sees for each shape the recorder keeps: an absent body says
 * whether it was evicted, retained or never recorded; a non-JSON body renders
 * as raw text; an SSE stream splits into Reasoning and Answer; a provider
 * error envelope shows its message; tool calls instead of text point at the
 * Tools tab; a still-streaming row says the text is partial; and a complete
 * row without usage says the provider did not report it.
 */

/** One trace row with sensible defaults. */
function row(over: Partial<TraceRow> = {}): TraceRow {
  return {
    id: 7,
    ts_ms: 1_787_400_000_000,
    model: "kimi-k3.1-pro",
    base_url: "http://127.0.0.1:8080/v1",
    provider: "local",
    http_status: 200,
    usage: { prompt: 120, completion: 40, reasoning: 0, cached: 0 },
    finish_reason: "stop",
    is_complete: true,
    version: 3,
    ttft_ms: 120,
    generation_ms: 800,
    reasoning_ms: null,
    connect_ms: 5,
    upload_ms: 1,
    server_ms: 20,
    tools_ms: null,
    prep_ms: null,
    compact_ms: null,
    backoff_ms: null,
    stall_ms: null,
    chunks: 4,
    error: null,
    cancelled: false,
    response_truncated: false,
    response_evicted: false,
    guard_cut: null,
    run_id: "run-1",
    attribution: null,
    cost_micros: 1_200,
    priced: true,
    retained: false,
    ...over,
  };
}

/** One request in full, with a plain-text response by default. */
function detail(over: Partial<TraceDetail> = {}): TraceDetail {
  return {
    ...row(),
    request_json: { messages: [] },
    response_raw: "The provider returned plain text.",
    request_truncated: false,
    raw_tool_calls: null,
    ...over,
  };
}

/** Render the tab for one detail (a detail is also a row). */
function show(over: Partial<TraceDetail> = {}): TraceDetail {
  const value = detail(over);
  render(TraceResponse, { props: { row: value, detail: value } });
  return value;
}

describe("TraceResponse absent bodies", () => {
  it("says when the response was evicted from the log", () => {
    show({ response_raw: null, response_evicted: true });
    expect(screen.getByText(/Response evicted\./)).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Answer" })).toBeNull();
  });

  it("says when only the journal metadata survived a restart", () => {
    show({ response_raw: null, retained: true });
    expect(screen.getByText(/Retained metadata\./)).toBeTruthy();
  });

  it("says when the call never produced a response body", () => {
    show({ response_raw: null });
    expect(screen.getByText(/No response recorded\./)).toBeTruthy();
  });
});

describe("TraceResponse readable text", () => {
  it("renders a non-JSON response as its raw text under Answer", () => {
    show({ response_raw: "A plain-text completion." });
    expect(screen.getByRole("heading", { name: "Answer" })).toBeTruthy();
    expect(screen.getByText("A plain-text completion.")).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Reasoning" })).toBeNull();
  });

  it("falls back to the raw text when a JSON body will not parse", () => {
    show({ response_raw: '{"choices": [broken' });
    expect(screen.getByText('{"choices": [broken')).toBeTruthy();
  });

  it("splits an SSE stream into Reasoning and Answer and marks it still streaming", () => {
    show({
      is_complete: false,
      response_raw: [
        'data: {"choices":[{"delta":{"reasoning_content":"Think first. "}}]}',
        "",
        'data: {"choices":[{"delta":{"content":"Hello"}}]}',
        "",
        "data: [DONE]",
      ].join("\n"),
    });

    expect(screen.getByText("Still streaming — this is text so far.")).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Reasoning" })).toBeTruthy();
    expect(screen.getByText("Think first.")).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Answer" })).toBeTruthy();
    expect(screen.getByText("Hello")).toBeTruthy();
  });

  it("shows a provider error envelope's message instead of an empty answer", () => {
    show({ response_raw: '{"error":{"message":"rate limited by the provider"}}' });
    expect(screen.getByRole("heading", { name: "Provider error" })).toBeTruthy();
    expect(screen.getByText("rate limited by the provider")).toBeTruthy();
    expect(screen.queryByText("Hello")).toBeNull();
  });

  it("points at the Tools tab when the call requested tools instead of text", () => {
    show({
      response_raw: '{"choices":[{"message":{"content":""}}]}',
      raw_tool_calls: [
        { id: "call_1", name: "read_file", arguments: "{}", truncated: false },
        { id: "call_2", name: "search", arguments: "{}", truncated: false },
      ],
    });
    expect(screen.getByText(/This call produced no answer text\./)).toBeTruthy();
    expect(screen.getByText(/It requested 2 tools instead — see Tools\./)).toBeTruthy();
  });

  it("says when a complete call reported no token usage", () => {
    show({ usage: null, response_raw: "An answer without usage." });
    expect(screen.getByText("The provider did not report token usage for this call.")).toBeTruthy();
  });
});

describe("TraceResponse multiple renders", () => {
  it("keeps every response body independent of the previous render", () => {
    show({ response_raw: "First body." });
    expect(screen.getByText("First body.")).toBeTruthy();
    cleanup();
    show({ response_raw: '{"error":{"message":"second render error"}}' });
    expect(screen.getByText("second render error")).toBeTruthy();
    expect(screen.queryByText("First body.")).toBeNull();
  });
});
