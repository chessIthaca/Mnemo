import { beforeEach, describe, expect, it } from "vitest";
import {
  HINT_CHOICES,
  ROUTING_COMMANDS,
  createRoutingTransport,
  createTauriRoutingTransport,
  fallbackText,
  hintChoiceOf,
  hintShown,
  learnedText,
  modeForHintChoice,
  setPreviewRoutingTransport,
  type DispatchRoutingSettings,
  type HintChoice,
  type RoutingModeName,
  type RoutingTransport,
  type RoutingTransportBindings,
  type TiersTopControl,
} from "./routingSettings";
import source from "./routingSettings.ts?raw";

/** A ready top-control wire, for the transport tests. */
const CONTROL: TiersTopControl = {
  choice: "suggest",
  knn_rows: 42,
  knn_min_rows: 30,
};

/** The Tauri bindings with every invoke recorded, for the transport tests. */
function recordingBindings() {
  const calls: { command: string; payload: Record<string, unknown> }[] = [];
  const bindings = {
    invoke: (async (command: string, payload?: Record<string, unknown>) => {
      calls.push({ command, payload: (payload as Record<string, unknown> | undefined) ?? {} });
      return CONTROL;
    }) as unknown as RoutingTransportBindings["invoke"],
  };
  return { calls, bindings };
}

describe("routingSettings", () => {
  beforeEach(() => setPreviewRoutingTransport(null));

  it("is null in a browser-only session until the preview seeds a transport", () => {
    expect(createRoutingTransport()).toBeNull();
    const seeded = {} as RoutingTransport;
    setPreviewRoutingTransport(seeded);
    expect(createRoutingTransport()).toBe(seeded);
    setPreviewRoutingTransport(null);
    expect(createRoutingTransport()).toBeNull();
  });

  it("wires the top control to its two commands, sending the choice by name", async () => {
    const { calls, bindings } = recordingBindings();
    const transport = createTauriRoutingTransport(bindings);
    await transport.topControl();
    await transport.saveTopControl("off");
    expect(calls.map((call) => call.command)).toEqual([
      "tiers_top_control_status",
      "save_tiers_top_control",
    ]);
    expect(calls[1].payload).toEqual({ choice: "off" });
  });

  it("reads the routing table through routing_settings_status", async () => {
    const { calls, bindings } = recordingBindings();
    await createTauriRoutingTransport(bindings).routingStatus();
    expect(calls.map((call) => call.command)).toEqual(["routing_settings_status"]);
    expect(calls[0].payload).toEqual({});
  });

  it("invokes only the routing commands", async () => {
    const { calls, bindings } = recordingBindings();
    const transport = createTauriRoutingTransport(bindings);
    await transport.topControl();
    await transport.saveTopControl("suggest");
    await transport.routingStatus();
    for (const call of calls) {
      expect((ROUTING_COMMANDS as readonly string[]).includes(call.command)).toBe(true);
    }
    // The removed decision-model commands must never come back here.
    const removed = [
      "laya_status",
      "laya_setup",
      "laya_disable",
      "save_laya_settings",
      "save_laya_hosted",
      "laya_test_hosted",
      "laya_check_start",
    ];
    for (const command of removed) {
      expect((ROUTING_COMMANDS as readonly string[]).includes(command)).toBe(false);
    }
  });

  it("names no Laya command in its source", () => {
    expect(source).not.toMatch(/laya/i);
  });

  it("maps every saved mode onto the Show/Hide control", () => {
    expect(hintChoiceOf("off")).toBe("hide");
    for (const mode of ["shadow", "suggest", "auto"] as const) {
      expect(hintChoiceOf(mode)).toBe("show");
    }
    expect(hintShown("off")).toBe(false);
    for (const mode of ["shadow", "suggest", "auto"] as const) {
      expect(hintShown(mode)).toBe(true);
    }
    // The two cards are Show then Hide, each with wording of its own.
    expect(HINT_CHOICES.map((card) => card.choice)).toEqual(["show", "hide"]);
    for (const card of HINT_CHOICES) expect(card.blurb.trim()).not.toBe("");
  });

  it("writes off for Hide and suggest for Show only from off", () => {
    const cases: [HintChoice, RoutingModeName, RoutingModeName | null][] = [
      ["hide", "off", null],
      ["hide", "shadow", "off"],
      ["hide", "suggest", "off"],
      ["hide", "auto", "off"],
      ["show", "off", "suggest"],
      ["show", "shadow", null],
      ["show", "suggest", null],
      ["show", "auto", null],
    ];
    for (const [choice, mode, expected] of cases) {
      expect(modeForHintChoice(choice, mode)).toBe(expected);
    }
  });

  it("words the learned line and the fallback line", () => {
    const control: TiersTopControl = { choice: "suggest", knn_rows: 42, knn_min_rows: 30 };
    expect(learnedText(control)).toBe("Learned from 42 finished steps; hints start at 30.");
    const settings: DispatchRoutingSettings = {
      mode: "suggest",
      knn_min_share: 0.8,
      knn_min_rows: 30,
      fallback_tier: "high",
    };
    expect(fallbackText(settings)).toBe("Tier auto without a clear hint runs on high.");
  });
});
