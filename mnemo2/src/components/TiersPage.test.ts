import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  emptyModel,
  type EndpointDetailDto,
  type SettingsTransport,
  type TierDto,
  type TiersDto,
} from "../lib/settingsEngine";
import {
  createTauriRoutingTransport,
  ROUTING_COMMANDS,
  type RoutingStatusWire,
  type RoutingTransport,
  type RoutingTransportBindings,
  type TiersTopControl,
} from "../lib/routingSettings";
import TiersPage from "./TiersPage.svelte";

/**
 * The Settings > Tiers page (plan d834ee41) against in-memory transports: the
 * routing hint block with its Show/Hide picks and learned-step count, the
 * ladder editor's required-trivial and fold hints, and the collapsed "What
 * the lead sees" preview. The page offers no classifier controls, and it calls
 * only the routing commands.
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
    use_responses_api: false,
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

/** The top control's wire, with per-test overrides. */
function control(overrides: Partial<TiersTopControl> = {}): TiersTopControl {
  return {
    choice: "suggest",
    knn_rows: 42,
    knn_min_rows: 30,
    ...overrides,
  };
}

/** The `routing_settings_status` wire, with per-test overrides (no `effort`
 * key — the real backend never sends one, and the old draft seeding it was the
 * false save prompt). */
function routingWireSnapshot(settings: Partial<RoutingStatusWire["settings"]> = {}): RoutingStatusWire {
  return {
    settings: {
      mode: "suggest",
      knn_min_share: 0.8,
      knn_min_rows: 30,
      fallback_tier: "high",
      ...settings,
    },
  };
}

/** An in-memory routing transport; every method is a spy the tests can read. */
function makeRouting(
  overrides: {
    control?: Partial<TiersTopControl>;
    saveRejects?: boolean;
  } = {},
) {
  let nextControl = control(overrides.control);
  const transport: RoutingTransport = {
    topControl: vi.fn(async () => structuredClone(nextControl)),
    routingStatus: vi.fn(async () => routingWireSnapshot({ mode: nextControl.choice })),
    saveTopControl: vi.fn(async (choice) => {
      if (overrides.saveRejects) throw new Error("Routing settings unavailable");
      nextControl = { ...nextControl, choice };
      return structuredClone(nextControl);
    }),
  };
  return { transport, readControl: () => nextControl };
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
    routing?: ReturnType<typeof makeRouting>;
    routingTransport?: RoutingTransport | null;
    ladder?: TiersDto;
    saveTiers?: (next: TiersDto) => Promise<TiersDto>;
    ontiers?: (next: TiersDto) => void;
  } = {},
) {
  const routing = options.routing ?? makeRouting();
  const loaded = options.ladder ?? ladder({ medium: { models: [] }, escalate: { models: [] } });
  const settings = makeSettings(loaded, options.saveTiers);
  const routingTransport = "routingTransport" in options ? (options.routingTransport ?? null) : routing.transport;
  const props = {
    transport: settings,
    routingTransport,
    endpoints: [endpoint("alpha", ["m1"])],
    tiers: loaded,
    ontiers: options.ontiers ?? (() => {}),
  };
  const rendered = render(TiersPage, props);
  return { ...rendered, routing, settings, loaded, props };
}

describe("TiersPage", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it("shows the routing hint block with the learned-step count", async () => {
    renderPage({ routing: makeRouting({ control: { knn_rows: 42, knn_min_rows: 30 } }) });
    expect(await screen.findByText("Learned from 42 finished steps; hints start at 30.")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Routing hint" })).toBeTruthy();
  });

  it("still shows the learned line below the start count, and says when hints start", async () => {
    renderPage({ routing: makeRouting({ control: { knn_rows: 12, knn_min_rows: 30 } }) });
    expect(await screen.findByText("Learned from 12 finished steps; hints start at 30.")).toBeTruthy();
  });

  it("shows shadow, suggest and auto as Show hints and off as Hide hints", async () => {
    for (const [choice, shown] of [
      ["shadow", true],
      ["suggest", true],
      ["auto", true],
      ["off", false],
    ] as const) {
      const page = renderPage({ routing: makeRouting({ control: { choice } }) });
      const scope = within(page.container);
      await scope.findByText(/^Learned from/);
      expect((scope.getByRole("radio", { name: /^Show hints/ }) as HTMLInputElement).checked).toBe(shown);
      expect((scope.getByRole("radio", { name: /^Hide hints/ }) as HTMLInputElement).checked).toBe(!shown);
      cleanup();
    }
  });

  it("mode off hides the hint: Hide is selected and no fallback line shows", async () => {
    const page = renderPage({ routing: makeRouting({ control: { choice: "off" } }) });
    const scope = within(page.container);
    await scope.findByText(/^Learned from/);
    expect((scope.getByRole("radio", { name: /^Hide hints/ }) as HTMLInputElement).checked).toBe(true);
    expect(scope.queryByText(/Tier auto without a clear hint/)).toBeNull();
  });

  it("a shown hint names the fallback tier", async () => {
    renderPage({ routing: makeRouting({ control: { choice: "auto" } }) });
    expect(await screen.findByText("Tier auto without a clear hint runs on high.")).toBeTruthy();
  });

  it("Hide hints saves off and Show hints saves suggest", async () => {
    const routing = makeRouting({ control: { choice: "suggest" } });
    renderPage({ routing });
    await screen.findByText(/^Learned from/);
    await fireEvent.click(screen.getByRole("radio", { name: /^Hide hints/ }));
    await waitFor(() => expect((screen.getByRole("radio", { name: /^Hide hints/ }) as HTMLInputElement).checked).toBe(true));
    expect(routing.transport.saveTopControl).toHaveBeenCalledWith("off");
    await fireEvent.click(screen.getByRole("radio", { name: /^Show hints/ }));
    await waitFor(() => expect((screen.getByRole("radio", { name: /^Show hints/ }) as HTMLInputElement).checked).toBe(true));
    expect(routing.transport.saveTopControl).toHaveBeenCalledWith("suggest");
    expect(routing.transport.saveTopControl).toHaveBeenCalledTimes(2);
  });

  it("a failed hint save shows the error", async () => {
    // pickHint's catch path: a refused save puts the message in the page's
    // alert slot instead of replacing the saved control.
    renderPage({ routing: makeRouting({ control: { choice: "suggest" }, saveRejects: true }) });
    await screen.findByText(/^Learned from/);
    await fireEvent.click(screen.getByRole("radio", { name: /^Hide hints/ }));
    expect(await screen.findByText("Routing settings unavailable")).toBeTruthy();
  });

  it("offers no Laya controls", async () => {
    const page = renderPage();
    const scope = within(page.container);
    await scope.findByText(/^Learned from/);
    expect(page.container.textContent).not.toMatch(/laya/i);
    expect(scope.queryByRole("checkbox")).toBeNull();
    expect(scope.queryByLabelText("Hosted URL")).toBeNull();
    expect(scope.queryByRole("button", { name: /Install|Turn on|Check again/ })).toBeNull();
    expect(scope.queryByRole("progressbar")).toBeNull();
  });

  it("invokes only the routing commands", async () => {
    const commands: string[] = [];
    const invoke = vi.fn(async (command: string, payload?: Record<string, unknown>) => {
      commands.push(command);
      if (command === "routing_settings_status") return routingWireSnapshot();
      if (command === "save_tiers_top_control") return { ...control(), choice: (payload?.choice as string) ?? "off" };
      return control();
    }) as unknown as RoutingTransportBindings["invoke"];
    const routing = createTauriRoutingTransport({ invoke });
    renderPage({ routingTransport: routing });
    await screen.findByText(/^Learned from/);
    await fireEvent.click(screen.getByRole("radio", { name: /^Hide hints/ }));
    await waitFor(() => expect(commands).toContain("save_tiers_top_control"));
    expect(commands.length).toBeGreaterThan(0);
    for (const command of commands) expect(ROUTING_COMMANDS).toContain(command);
  });

  it("the dispatch preview offers auto only for suggest and auto", async () => {
    const line = "auto - pick from similar finished steps, else the fallback tier (never escalate)";
    for (const [choice, shown] of [
      ["suggest", true],
      ["auto", true],
      ["off", false],
      ["shadow", false],
    ] as const) {
      const page = renderPage({ routing: makeRouting({ control: { choice } }) });
      const scope = within(page.container);
      await scope.findByText(/^Learned from/);
      expect(page.container.textContent?.includes(line)).toBe(shown);
      cleanup();
    }
  });

  it("explains routing settings need the desktop app without a routing transport", async () => {
    renderPage({ routingTransport: null });
    expect(await screen.findByText("Routing settings are available in the desktop app.")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Trivial tier" })).toBeTruthy();
  });

  it("keeps the trivial tier's last model — the remove button refuses", async () => {
    renderPage({ routing: makeRouting() });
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
    renderPage({ routing: makeRouting() });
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
});
