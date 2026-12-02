import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { IndexPass } from "../lib/indexingEngine";
import { emptyModel, type EndpointDetailDto, type SettingsTransport, type TierDto, type TiersDto } from "../lib/settingsEngine";
import type { EvalRecord, LayaEvent, LayaFlagKey, LayaStatus, LayaTransport, RoutingStatusWire, TiersTopControl } from "../lib/layaSettings";
import { LAYA_HOSTED_NOTE } from "../lib/layaSettings";
import TiersPage from "./TiersPage.svelte";

/**
 * The Settings > Tiers page (plan 8106337a) against in-memory transports: the
 * top control's readiness states and one-save picks (with a hint, not a lock,
 * below the unlock count), the self-running Laya check with its progress,
 * result and failure states, the ladder editor's required-trivial and fold
 * hints, and the read-only collapsed sections. No tuning inputs are left:
 * the check applies the gates itself.
 */

function endpoint(name: string, models: string[]): EndpointDetailDto {
  return {
    name,
    kind: "openai",
    base_url: `https://${name}.example/v1/`,
    has_api_key: true,
    max_context: null,
    max_output_tokens: null,
    max_concurrent: null,
    multimodal: false,
    supports_reasoning_effort: true,
    reasoning_effort: null,
    supports_strict_schema: null,
    workspace_id: null,
    temperature: null,
    models: models.map((id) => ({
      ...emptyModel(id),
      price: { input_per_1m: 1.5, output_per_1m: 2.5, cached_per_1m: 0 },
    })),
  };
}

/** One rung; per-test overrides keep the fixtures short. */
function rung(id: string, overrides: Partial<TierDto> = {}): TierDto {
  return {
    id,
    name: id[0].toUpperCase() + id.slice(1),
    definition: `${id} work`,
    models: ["alpha/m1"],
    effort: null,
    role: id === "escalate" ? "escalate" : null,
    resolves_to: { trivial: "trivial", routine: "trivial", medium: "routine", high: "medium", escalate: "high" }[id] ?? "trivial",
    claude_agent: null,
    claude_agent_effort: null,
    ...overrides,
  };
}

/** A five-rung ladder; empty tiers fold down per test. */
function ladder(overrides: Record<string, Partial<TierDto>> = {}): TiersDto {
  return {
    tiers: [
      rung("trivial", overrides.trivial),
      rung("routine", overrides.routine),
      rung("medium", overrides.medium),
      rung("high", overrides.high),
      rung("escalate", overrides.escalate),
    ],
  };
}

/** The status the page opens with, with per-test overrides. */
function status(overrides: Partial<LayaStatus> = {}): LayaStatus {
  return {
    enabled: true,
    installed: true,
    status: "ready",
    flags: {
      auto_type_memories: false,
      failure_triage: false,
      failure_triage_knn: false,
      steer_tool_choice: false,
    },
    backend: "managed",
    hosted_url: null,
    hosted_key_set: false,
    ...overrides,
  };
}

/** The top control's wire, with per-test overrides. */
function control(overrides: Partial<TiersTopControl> = {}): TiersTopControl {
  return {
    choice: "suggest",
    laya_status: "ready",
    checkpoint: "Laya (English)",
    knn_rows: 42,
    knn_min_rows: 30,
    ...overrides,
  };
}

/** The routing wire, with per-test overrides (no `effort` key — the real
 * backend never sends one, and the old draft seeding it was the false
 * save prompt). */
function routingWireSnapshot(
  settingsOverrides: Partial<RoutingStatusWire["settings"]> = {},
  summaryOverrides: Partial<RoutingStatusWire["summary"]> = {},
  evalRecord: EvalRecord | null = null,
): RoutingStatusWire {
  return {
    settings: {
      mode: "suggest",
      min_confidence_4: 0.4,
      min_confidence_3: 0.475,
      min_confidence_2: 0.6,
      knn_min_share: 0.8,
      knn_min_rows: 30,
      fallback_tier: "high",
      nudges: true,
      min_words: 20,
      ...settingsOverrides,
    },
    summary: {
      decisions_by_mode: { shadow: 31, suggest: 8 },
      agreement_rate: null,
      laya_accuracy: null,
      lead_accuracy: null,
      labelled: 42,
      overrides_by_source: {},
      nudges: 0,
      nudges_acted_on: 0,
      eval_date: null,
      ...summaryOverrides,
    },
    eval: evalRecord,
  };
}

/** The last check's record, with per-test overrides. */
function evalRecord(overrides: Partial<EvalRecord> = {}): EvalRecord {
  return {
    date: "2026-11-05",
    min_confidence_4: 0.5,
    min_confidence_3: 0.475,
    min_confidence_2: 0.6,
    routed_share: 0.017,
    accuracy: 1,
    fingerprint: null,
    ...overrides,
  };
}

/** An in-memory Laya transport; every method is a spy the tests can read. */
function makeLaya(
  overrides: {
    control?: Partial<TiersTopControl>;
    layaStatus?: Partial<LayaStatus>;
    routing?: {
      settings?: Partial<RoutingStatusWire["settings"]>;
      summary?: Partial<RoutingStatusWire["summary"]>;
      eval?: EvalRecord | null;
    };
    saveFlagRejects?: boolean;
    /** What `laya_test_hosted` answers in this test. */
    hostedTest?: { ok: boolean; error: string | null };
  } = {},
) {
  let nextControl = control(overrides.control);
  let nextStatus = status(overrides.layaStatus);
  const handlers: ((event: LayaEvent) => void)[] = [];
  const routing = overrides.routing ?? {};
  const transport: LayaTransport = {
    status: vi.fn(async () => structuredClone(nextStatus)),
    topControl: vi.fn(async () => structuredClone(nextControl)),
    routingStatus: vi.fn(async () =>
      routingWireSnapshot({ mode: nextControl.choice, ...routing.settings }, routing.summary, routing.eval ?? null),
    ),
    saveTopControl: vi.fn(async (choice) => {
      nextControl = {
        ...nextControl,
        choice,
      };
      return structuredClone(nextControl);
    }),
    setup: vi.fn(async () => undefined),
    disable: vi.fn(async () => undefined),
    saveFlag: vi.fn(async (key: LayaFlagKey, value: boolean) => {
      if (overrides.saveFlagRejects) throw new Error("Laya settings unavailable");
      nextStatus = { ...nextStatus, flags: { ...nextStatus.flags, [key]: value } };
    }),
    checkLaya: vi.fn(async () => undefined),
    saveHosted: vi.fn(async (url, apiKey) => {
      nextStatus = {
        ...nextStatus,
        backend: url === null ? "managed" : "hosted",
        hosted_url: url,
        hosted_key_set: apiKey === "" ? false : apiKey !== null || nextStatus.hosted_key_set,
      };
    }),
    testHosted: vi.fn(async () => overrides.hostedTest ?? { ok: true, error: null }),
    onLayaEvent: vi.fn(async (handler: (event: LayaEvent) => void) => {
      handlers.push(handler);
      return () => {};
    }),
  };
  return {
    transport,
    readControl: () => nextControl,
    /** Push a `SetupEvent` at the page, as the real engine would. */
    emit: (event: LayaEvent) => {
      for (const handler of handlers) handler(event);
    },
  };
}

/** An in-memory settings transport; only the ladder rides it here. */
function makeSettings(loaded: TiersDto, saveTiers?: (next: TiersDto) => Promise<TiersDto>) {
  return {
    endpoints: vi.fn(async () => [endpoint("alpha", ["m1"])]),
    upsertEndpoint: vi.fn(),
    removeEndpoint: vi.fn(),
    setApiKey: vi.fn(),
    testEndpoint: vi.fn(),
    listProviderModels: vi.fn(),
    endpointUsage: vi.fn(async () => []),
    tiers: vi.fn(async () => loaded),
    saveTiers: saveTiers ?? vi.fn(async (next: TiersDto) => structuredClone(next)),
  } as unknown as SettingsTransport;
}

function renderPage(
  options: {
    laya?: ReturnType<typeof makeLaya>;
    ladder?: TiersDto;
    evalPass?: IndexPass | null;
    saveTiers?: (next: TiersDto) => Promise<TiersDto>;
    ontiers?: (next: TiersDto) => void;
  } = {},
) {
  const laya = options.laya ?? makeLaya();
  const loaded = options.ladder ?? ladder({ medium: { models: [] }, escalate: { models: [] } });
  const settings = makeSettings(loaded, options.saveTiers);
  const props = {
    transport: settings,
    layaTransport: laya.transport,
    endpoints: [endpoint("alpha", ["m1"])],
    tiers: loaded,
    ontiers: options.ontiers ?? (() => {}),
    evalPass: options.evalPass ?? null,
  };
  const rendered = render(TiersPage, props);
  return { ...rendered, laya, settings, loaded, props };
}

describe("TiersPage", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it("disables the three Laya choices when Laya is not installed and offers the install", async () => {
    renderPage({ laya: makeLaya({ control: { choice: "off", laya_status: "not_installed" } }) });
    // The readiness line only renders once the control's wire has loaded.
    await screen.findByText("Laya is not installed");
    const watch = screen.getByRole("radio", { name: /Watch only/ });
    const suggest = screen.getByRole("radio", { name: /^Suggest/ });
    const auto = screen.getByRole("radio", { name: /^Auto/ });
    expect((watch as HTMLInputElement).disabled).toBe(true);
    expect((suggest as HTMLInputElement).disabled).toBe(true);
    expect((auto as HTMLInputElement).disabled).toBe(true);
    // The lead-picks choice stays pickable.
    expect((screen.getByRole("radio", { name: /No: the lead picks/ }) as HTMLInputElement).disabled).toBe(false);
    expect(screen.getByRole("button", { name: "Install Laya" })).toBeTruthy();
  });

  it("offers Turn on while Laya is off, and a warning that the saved choice cannot run", async () => {
    renderPage({ laya: makeLaya({ control: { choice: "shadow", laya_status: "disabled" } }) });
    await screen.findByRole("button", { name: "Turn on" });
    expect(screen.getByText("Laya is off")).toBeTruthy();
    expect(screen.getByText(/needs Laya running/)).toBeTruthy();
  });

  it("describes the top control as Mnemo2's own and shows no Reflex switch", async () => {
    renderPage();
    expect(await screen.findByText("Sets how Mnemo2 picks a worker's tier.")).toBeTruthy();
    // The kernel's per-turn routing switches never reach the page.
    expect(screen.queryByRole("checkbox", { name: /Reflex/ })).toBeNull();
  });

  it("offers Retry with the failure's error after a failed start", async () => {
    renderPage({ laya: makeLaya({ control: { choice: "suggest", laya_status: "failed" } }) });
    await screen.findByRole("button", { name: "Retry" });
    expect(screen.getByText("Laya failed to start")).toBeTruthy();
  });

  it("shows the checkpoint and the kNN labelled-worker count when ready", async () => {
    renderPage({ laya: makeLaya({ control: { choice: "suggest", laya_status: "ready", checkpoint: "Laya (English)", knn_rows: 42, knn_min_rows: 30 } }) });
    expect(await screen.findByText("Laya (English) ready")).toBeTruthy();
    expect(screen.getByText("Learned from 42 finished workers.")).toBeTruthy();
  });

  it("says when Laya starts using what it has learned, while it is below that count", async () => {
    renderPage({ laya: makeLaya({ control: { choice: "suggest", laya_status: "ready", knn_rows: 12, knn_min_rows: 30 } }) });
    expect(await screen.findByText("Learned from 12 finished workers; it starts using them at 30.")).toBeTruthy();
  });

  it("saves the picked choice once through the combined command", async () => {
    const page = renderPage({ laya: makeLaya({ control: { choice: "off" } }) });
    await screen.findByRole("radio", { name: /Watch only/ });
    await fireEvent.click(screen.getByRole("radio", { name: /Watch only/ }));
    await waitFor(() => expect(page.laya.transport.saveTopControl).toHaveBeenCalledTimes(1));
    expect(page.laya.transport.saveTopControl).toHaveBeenCalledWith("shadow");
  });

  it("keeps the trivial tier's last model — the remove button refuses", async () => {
    renderPage({ laya: makeLaya() });
    const trivial = await screen.findByRole("region", { name: "Trivial tier" });
    expect(
      (within(trivial).getByRole("button", { name: "Remove alpha/m1 from Trivial" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect(within(trivial).getByText("required: the default model")).toBeTruthy();
  });

  it("refuses to save a ladder whose trivial tier has no model", async () => {
    // A hand-edited endpoints.toml can load trivial empty; the page refuses
    // to save it back, naming the required default model.
    const page = renderPage({ ladder: ladder({ trivial: { models: [] } }) });
    await screen.findByRole("button", { name: "Save tiers" });
    await fireEvent.click(screen.getByRole("button", { name: "Save tiers" }));
    expect(
      await screen.findByText(/The trivial tier must have a model/),
    ).toBeTruthy();
    expect(page.settings.saveTiers).not.toHaveBeenCalled();
  });

  it("hints at the tier an empty tier folds down to, and notes escalate", async () => {
    renderPage({ laya: makeLaya() });
    const medium = await screen.findByRole("region", { name: "Medium tier" });
    expect(within(medium).getByText("uses Routine's model")).toBeTruthy();
    const escalate = screen.getByRole("region", { name: "Escalate tier" });
    expect(within(escalate).getByText("only after a lower tier failed")).toBeTruthy();
  });

  it("offers Run as on every tier but escalate, with the agent choices in order", async () => {
    renderPage();
    for (const name of ["Trivial", "Routine", "Medium", "High"]) {
      const tier = await screen.findByRole("region", { name: `${name} tier` });
      expect(within(tier).getByLabelText("Run as")).toBeTruthy();
    }
    const high = screen.getByRole("region", { name: "High tier" });
    const select = within(high).getByLabelText("Run as") as HTMLSelectElement;
    expect(select.value).toBe("");
    expect(Array.from(select.options).map((option) => option.textContent?.trim())).toEqual([
      "Mnemo models",
      "Claude Code agent — Opus",
      "Claude Code agent — Sonnet",
      "Claude Code agent — Haiku",
      "Claude Code agent — Fable",
    ]);
    const escalate = screen.getByRole("region", { name: "Escalate tier" });
    expect(within(escalate).queryByLabelText("Run as")).toBeNull();
    expect(within(escalate).queryByText("Run as")).toBeNull();
  });

  it("picks Opus on High: hint, preview suffix, and the saved wire", async () => {
    const saveTiers = vi.fn(async (next: TiersDto) => structuredClone(next));
    const page = renderPage({ saveTiers });
    const high = await screen.findByRole("region", { name: "High tier" });
    const select = within(high).getByLabelText("Run as") as HTMLSelectElement;
    await fireEvent.change(select, { target: { value: "opus" } });
    // The hint under the select explains when the choice applies.
    expect(
      within(high).getByText(
        "When Claude Code leads, this tier runs on your Claude Code agent, and Mnemo follows it through its transcript; the models above are used otherwise.",
      ),
    ).toBeTruthy();
    // The preview line carries the same suffix the backend's tier_guidance adds.
    expect(page.container.textContent).toContain(
      "high (High) - high work: alpha/m1 ($1.5/$2.5); runs as a Claude Code agent (opus) when Claude Code leads",
    );
    // With an effort set, the suffix stays at the very end of the line.
    await fireEvent.input(within(high).getByLabelText("Effort"), { target: { value: "high" } });
    expect(page.container.textContent).toContain(
      "high (High) - high work: alpha/m1 ($1.5/$2.5); effort high; runs as a Claude Code agent (opus) when Claude Code leads",
    );

    await fireEvent.click(screen.getByRole("button", { name: "Save tiers" }));
    await waitFor(() => expect(saveTiers).toHaveBeenCalledTimes(1));
    const sent = saveTiers.mock.calls[0][0];
    expect(sent.tiers.find((tier) => tier.id === "high")?.claude_agent).toBe("opus");
    expect(sent.tiers.filter((tier) => tier.id !== "high").every((tier) => tier.claude_agent === null)).toBe(true);
  });

  it("Discard drops the Run as pick back to Mnemo models", async () => {
    const page = renderPage();
    const high = await screen.findByRole("region", { name: "High tier" });
    await fireEvent.change(within(high).getByLabelText("Run as"), { target: { value: "opus" } });
    expect(within(high).getByText(/When Claude Code leads/)).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() =>
      expect((within(high).getByLabelText("Run as") as HTMLSelectElement).value).toBe(""),
    );
    expect(within(high).queryByText(/When Claude Code leads/)).toBeNull();
    expect(page.container.textContent).not.toContain("runs as a Claude Code agent");
  });

  it("picks Opus at xhigh effort: preview suffix, and the saved wire", async () => {
    const saveTiers = vi.fn(async (next: TiersDto) => structuredClone(next));
    const page = renderPage({ saveTiers });
    const high = await screen.findByRole("region", { name: "High tier" });
    await fireEvent.change(within(high).getByLabelText("Run as"), { target: { value: "opus" } });
    const effort = within(high).getByLabelText("Agent effort") as HTMLSelectElement;
    // The effort choices, in the order the design fixes.
    expect(Array.from(effort.options).map((option) => option.textContent?.trim())).toEqual([
      "Default",
      "low",
      "medium",
      "high",
      "xhigh",
      "max",
    ]);
    await fireEvent.change(effort, { target: { value: "xhigh" } });
    // The preview line carries the same suffix the backend's tier_guidance adds.
    expect(page.container.textContent).toContain(
      "high (High) - high work: alpha/m1 ($1.5/$2.5); runs as a Claude Code agent (opus, xhigh effort) when Claude Code leads",
    );
    await fireEvent.click(screen.getByRole("button", { name: "Save tiers" }));
    await waitFor(() => expect(saveTiers).toHaveBeenCalledTimes(1));
    const sent = saveTiers.mock.calls[0][0];
    expect(sent.tiers.find((tier) => tier.id === "high")?.claude_agent_effort).toBe("xhigh");
    expect(sent.tiers.filter((tier) => tier.id !== "high").every((tier) => tier.claude_agent_effort === null)).toBe(true);
  });

  it("switching Run as back to Mnemo models clears the agent effort", async () => {
    const page = renderPage({ ladder: ladder({ high: { claude_agent: "opus", claude_agent_effort: "xhigh" } }) });
    const high = await screen.findByRole("region", { name: "High tier" });
    expect((within(high).getByLabelText("Agent effort") as HTMLSelectElement).value).toBe("xhigh");
    await fireEvent.change(within(high).getByLabelText("Run as"), { target: { value: "" } });
    expect(within(high).queryByLabelText("Agent effort")).toBeNull();
    expect(page.container.textContent).not.toContain("runs as a Claude Code agent");
    // Picking an agent again starts at Default, not the cleared effort.
    await fireEvent.change(within(high).getByLabelText("Run as"), { target: { value: "sonnet" } });
    expect((within(high).getByLabelText("Agent effort") as HTMLSelectElement).value).toBe("");
  });

  it("offers no Agent effort while Run as is Mnemo models", async () => {
    renderPage();
    for (const name of ["Trivial", "Routine", "Medium", "High"]) {
      const tier = await screen.findByRole("region", { name: `${name} tier` });
      expect(within(tier).queryByLabelText("Agent effort")).toBeNull();
    }
    const escalate = screen.getByRole("region", { name: "Escalate tier" });
    expect(within(escalate).queryByLabelText("Agent effort")).toBeNull();
  });

  it("shows the Laya label chips only while Laya helps pick", async () => {
    const helping = renderPage({ laya: makeLaya({ control: { choice: "suggest" } }) });
    const helpingScope = within(helping.container);
    // The kNN line only renders once the control's wire has loaded.
    await waitFor(() => expect(helpingScope.getByText("Learned from 42 finished workers.")).toBeTruthy());
    expect(helpingScope.getByText("Laya: involved")).toBeTruthy();
    expect(helpingScope.getByText("Laya: hard")).toBeTruthy();
    expect(helpingScope.getByText("Laya: routine")).toBeTruthy();
    // Escalate is never offered a label.
    const escalate = helpingScope.getByRole("region", { name: "Escalate tier" });
    expect(within(escalate).queryByText(/Laya:/)).toBeNull();

    const notHelping = renderPage({ laya: makeLaya({ control: { choice: "off" } }) });
    const offScope = within(notHelping.container);
    await waitFor(() => expect(offScope.getByRole("region", { name: "Medium tier" })).toBeTruthy());
    // With the lead picking, no rung carries a Laya label.
    expect(offScope.queryByText("Laya: involved")).toBeNull();
    expect(offScope.queryByText("Laya: routine")).toBeNull();
  });

  it("hides 'How Laya is doing' for 'No: the lead picks' and shows it read-only when Laya helps", async () => {
    const off = renderPage({ laya: makeLaya({ control: { choice: "off" } }) });
    await screen.findByText("Laya (English) ready");
    expect(off.container.textContent).not.toContain("How Laya is doing");

    const helping = renderPage({ laya: makeLaya() });
    const summary = await within(helping.container).findByText("How Laya is doing");
    await fireEvent.click(summary);
    expect(within(helping.container).getByText("Set by the Laya check.")).toBeTruthy();
    // The gates row is read-only text, three two-decimal numbers.
    expect(helping.container.textContent).toContain("0.40 / 0.47 / 0.60");
    expect(within(helping.container).queryByLabelText(/gate/i)).toBeNull();
  });

  it("has no tuning inputs", async () => {
    renderPage();
    await screen.findByText("Laya (English) ready");
    expect(screen.queryByLabelText("Four-label gate")).toBeNull();
    expect(screen.queryByText("Run eval")).toBeNull();
    expect(screen.queryByText(/Force on/)).toBeNull();
    expect(screen.queryByLabelText("trivial effort")).toBeNull();
  });

  it("shows the check's progress", async () => {
    renderPage({ evalPass: { state: "running", done: 34, total: 207, detail: null } });
    expect(await screen.findByText(/34 of 207 test tasks/)).toBeTruthy();
    const bar = screen.getByRole("progressbar", { name: "Laya check progress" });
    expect(bar.getAttribute("aria-valuenow")).toBe("16");
  });

  it("shows a failed check as an alert", async () => {
    renderPage({ evalPass: { state: "failed", done: 10, total: 207, detail: "Laya stopped answering" } });
    expect(
      await screen.findByText("The Laya check failed: Laya stopped answering"),
    ).toBeTruthy();
  });

  it("shows the last check and the coverage note", async () => {
    renderPage({ laya: makeLaya({ routing: { eval: evalRecord() } }) });
    expect(
      await screen.findByText("Last checked 2026-11-05: confident on 2% of test tasks, 100% of those right."),
    ).toBeTruthy();
    expect(
      screen.getByText("Laya leaves most choices to the lead until it has learned from more finished workers."),
    ).toBeTruthy();
  });

  it("Check again calls the transport, and it is disabled while running", async () => {
    const page = renderPage();
    const again = await screen.findByRole("button", { name: "Check again" });
    expect((again as HTMLButtonElement).disabled).toBe(false);
    await fireEvent.click(again);
    await waitFor(() => expect(page.laya.transport.checkLaya).toHaveBeenCalledTimes(1));

    const busy = renderPage({ evalPass: { state: "running", done: 34, total: 207, detail: null } });
    const busyAgain = await within(busy.container).findByRole("button", { name: "Check again" });
    expect((busyAgain as HTMLButtonElement).disabled).toBe(true);
  });

  it("re-reads routing when a check finishes", async () => {
    const page = renderPage({ evalPass: { state: "running", done: 10, total: 207, detail: null } });
    await waitFor(() => expect(page.laya.transport.routingStatus).toHaveBeenCalledTimes(1));
    await page.rerender({ evalPass: { state: "done", done: 207, total: 207, detail: "Confident on 2% of test tasks" } });
    await waitFor(() => expect(page.laya.transport.routingStatus).toHaveBeenCalledTimes(2));
  });

  it("a choice below its unlock count saves directly with a hint", async () => {
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const page = renderPage({ laya: makeLaya({ routing: { summary: { labelled: 0 } } }) });
    const hint = await screen.findByText(/Best after/);
    expect(hint.textContent).toContain("0 of 30 decisions with outcome labels");
    await fireEvent.click(screen.getByRole("radio", { name: /^Auto/ }));
    await waitFor(() => expect(page.laya.transport.saveTopControl).toHaveBeenCalledWith("auto"));
    // No force, no confirm — the pick saves straight through.
    expect(confirm).not.toHaveBeenCalled();
    confirm.mockRestore();
  });

  it("a flag switch saves at once and reverts on failure", async () => {
    const page = renderPage({ laya: makeLaya() });
    const box = await within(page.container).findByRole("checkbox", { name: /Auto-type memories/ });
    expect((box as HTMLInputElement).checked).toBe(false);
    await fireEvent.click(box);
    await waitFor(() => expect(page.laya.transport.saveFlag).toHaveBeenCalledWith("auto_type_memories", true));
    // The save refreshed the snapshot: the switch stays on.
    expect(
      (within(page.container).getByRole("checkbox", { name: /Auto-type memories/ }) as HTMLInputElement)
        .checked,
    ).toBe(true);

    const failing = renderPage({ laya: makeLaya({ saveFlagRejects: true }) });
    const failingBox = await within(failing.container).findByRole("checkbox", { name: /Auto-type memories/ });
    await fireEvent.click(failingBox);
    await waitFor(() => expect(failing.laya.transport.saveFlag).toHaveBeenCalledTimes(1));
    // The save refused: the box goes back and the error shows.
    expect(
      (within(failing.container).getByRole("checkbox", { name: /Auto-type memories/ }) as HTMLInputElement)
        .checked,
    ).toBe(false);
    expect(await within(failing.container).findByText("Laya settings unavailable")).toBeTruthy();
  });

  it("the ladder is not dirty after a save that changes resolves_to", async () => {
    // The backend normalizes a rung's fold target on save; the stored copy
    // then differs from the draft. The page must re-seed the draft from it,
    // or every leave asks about "unsaved" changes that were already saved.
    const saveTiers = vi.fn(async (next: TiersDto) => {
      const stored = structuredClone(next);
      stored.tiers[2].resolves_to = "trivial";
      return stored;
    });
    const ontiers = vi.fn();
    const page = renderPage({ saveTiers, ontiers });
    const routine = await screen.findByRole("region", { name: "Routine tier" });
    await fireEvent.input(within(routine).getByLabelText(/^Definition/), { target: { value: "Edited: cheap chatter only" } });
    expect((screen.getByRole("button", { name: "Save tiers" }) as HTMLButtonElement).disabled).toBe(false);

    await fireEvent.click(screen.getByRole("button", { name: "Save tiers" }));
    await waitFor(() => expect(ontiers).toHaveBeenCalledTimes(1));
    // The dialog hands the stored copy back through ontiers + rerender.
    await page.rerender({ tiers: ontiers.mock.calls[0][0] as TiersDto });
    await waitFor(() =>
      expect((screen.getByRole("button", { name: "Save tiers" }) as HTMLButtonElement).disabled).toBe(true),
    );
  });

  it("defaults to this computer and shows no hosted fields", async () => {
    renderPage();
    const local = (await screen.findByRole("radio", { name: /On this computer/ })) as HTMLInputElement;
    expect(local.checked).toBe(true);
    expect(screen.queryByLabelText("Hosted URL")).toBeNull();
    expect(screen.queryByLabelText("Hosted API key")).toBeNull();
    expect(screen.queryByText(LAYA_HOSTED_NOTE)).toBeNull();
  });

  it("shows the saved hosted URL, a password key field and the saved placeholder", async () => {
    renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: true },
        control: { choice: "suggest", laya_status: "ready" },
      }),
    });
    const url = (await screen.findByLabelText("Hosted URL")) as HTMLInputElement;
    // The form opens on the saved mode, URL already filled in.
    expect(url.value).toBe("https://jev.example");
    const key = screen.getByLabelText("Hosted API key") as HTMLInputElement;
    expect(key.type).toBe("password");
    // Write-only: the key is never sent to the page, only whether one exists.
    expect(key.value).toBe("");
    expect(key.placeholder).toBe("Saved. Type to replace.");
    expect(screen.getByText(LAYA_HOSTED_NOTE)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Test" })).toBeTruthy();
  });

  it("leaves the placeholder empty when no hosted key is saved", async () => {
    renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: false },
      }),
    });
    const key = (await screen.findByLabelText("Hosted API key")) as HTMLInputElement;
    expect(key.placeholder).toBe("");
  });

  it("saves the hosted URL with a null key when the key field is empty", async () => {
    const page = renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: true },
      }),
    });
    await screen.findByLabelText("Hosted URL");
    await fireEvent.click(screen.getByRole("button", { name: "Save" }));
    // null keeps the saved key; only an empty string removes it.
    await waitFor(() =>
      expect(page.laya.transport.saveHosted).toHaveBeenCalledWith("https://jev.example", null),
    );
  });

  it("clears the key field after a successful save", async () => {
    const page = renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: false },
      }),
    });
    const key = (await screen.findByLabelText("Hosted API key")) as HTMLInputElement;
    await fireEvent.input(key, { target: { value: "sk-secret" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(page.laya.transport.saveHosted).toHaveBeenCalledWith("https://jev.example", "sk-secret"),
    );
    // The page keeps no key past the save.
    await waitFor(() =>
      expect((screen.getByLabelText("Hosted API key") as HTMLInputElement).value).toBe(""),
    );
  });

  it("switching back to this computer saves no URL", async () => {
    const page = renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: true },
      }),
    });
    await screen.findByLabelText("Hosted URL");
    await fireEvent.click(screen.getByRole("radio", { name: /On this computer/ }));
    await fireEvent.click(screen.getByRole("button", { name: "Use this computer" }));
    await waitFor(() => expect(page.laya.transport.saveHosted).toHaveBeenCalledWith(null, null));
  });

  it("Remove key sends an empty key and keeps the URL", async () => {
    const page = renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: true },
      }),
    });
    await screen.findByLabelText("Hosted URL");
    await fireEvent.click(screen.getByRole("button", { name: "Remove key" }));
    await waitFor(() =>
      expect(page.laya.transport.saveHosted).toHaveBeenCalledWith("https://jev.example", ""),
    );
  });

  it("disables Save while the hosted URL is empty", async () => {
    renderPage();
    await screen.findByRole("radio", { name: /Hosted service/ });
    await fireEvent.click(screen.getByRole("radio", { name: /Hosted service/ }));
    expect((screen.getByLabelText("Hosted URL") as HTMLInputElement).value).toBe("");
    expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("Test reports Connected", async () => {
    const page = renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: true },
      }),
    });
    await screen.findByLabelText("Hosted URL");
    await fireEvent.click(screen.getByRole("button", { name: "Test" }));
    await waitFor(() =>
      expect(page.laya.transport.testHosted).toHaveBeenCalledWith("https://jev.example", null),
    );
    expect(await screen.findByText("Connected")).toBeTruthy();
  });

  it("Test shows the error the service returned", async () => {
    renderPage({
      laya: makeLaya({
        layaStatus: { backend: "hosted", hosted_url: "https://jev.example", hosted_key_set: true },
        hostedTest: { ok: false, error: "401 Unauthorized" },
      }),
    });
    await screen.findByLabelText("Hosted URL");
    await fireEvent.click(screen.getByRole("button", { name: "Test" }));
    expect(await screen.findByText("401 Unauthorized")).toBeTruthy();
  });

  it("hides the install button and the download progress when Laya is hosted", async () => {
    const page = renderPage({
      laya: makeLaya({
        control: { choice: "off", laya_status: "not_installed" },
        layaStatus: {
          backend: "hosted",
          hosted_url: "https://jev.example",
          hosted_key_set: true,
          installed: false,
          status: "not_installed",
        },
      }),
    });
    await screen.findByLabelText("Hosted URL");
    // Hosted Laya is never installed: the managed install path stays hidden.
    expect(screen.queryByRole("button", { name: "Install Laya" })).toBeNull();
    expect(screen.getByRole("button", { name: "Turn on" })).toBeTruthy();
    page.laya.emit({ type: "progress", step: "laya_runtime", label: "Downloading the checkpoint", fraction: 0.4 });
    await waitFor(() => expect(screen.queryByRole("progressbar", { name: "Install progress" })).toBeNull());
    expect(screen.queryByText("Downloading the checkpoint")).toBeNull();
  });

  it("still shows the download progress when Laya is managed", async () => {
    const page = renderPage({
      laya: makeLaya({ control: { choice: "off", laya_status: "not_installed" } }),
    });
    await screen.findByText("Laya is not installed");
    page.laya.emit({ type: "progress", step: "laya_runtime", label: "Downloading the checkpoint", fraction: 0.4 });
    expect(await screen.findByText("Downloading the checkpoint")).toBeTruthy();
    expect(screen.getByRole("progressbar", { name: "Install progress" })).toBeTruthy();
  });
});
