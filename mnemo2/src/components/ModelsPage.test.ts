import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EmbedderEvent, ModelSettings, ModelSettingsSection, ModelSettingsTransport, TaskModels } from "../lib/modelSettings";
import { emptyModel, type EndpointDetailDto } from "../lib/settingsEngine";
import ModelsPage from "./ModelsPage.svelte";

/**
 * ModelsPage — the compaction, vision, code-indexing and budget sections of
 * the Models settings page, each with its own save button. The transport is
 * a prop, so the tests hand the page a fake directly.
 */

function sampleSettings(): ModelSettings {
  return {
    task_models: {
      summarize: null,
    },
    default_model: "openrouter/gpt-5.2",
    vision_model: "openrouter/gpt-5.2",
    vision_warning: null,
    embedding: {
      selected: "all-MiniLM-L6-v2",
      status: "missing",
      options: [
        { id: "bge-small-en-v1.5", label: "BGE small en v1.5", size_mb: 133, installed: true },
        { id: "all-MiniLM-L6-v2", label: "MiniLM — default", size_mb: 90, installed: false },
        { id: "nomic-embed-text-v1.5", label: "Nomic embed text v1.5", size_mb: 273, installed: false },
        { id: "hash", label: "Keyword only", size_mb: 0, installed: true },
      ],
    },
    optimizer: {
      delta_reads: true,
      compress_output: true,
      archive: true,
      compaction_survival: true,
      quality_score: true,
      lean_output_nudge: true,
      recall_delta: false,
      idle_compaction: true,
      archive_min_chars: 2400,
      compress_min_chars: 3000,
      lean_output_fill_pct: 80,
      nudge_cooldown_requests: 4,
      compress_extra_commands: ["cargo test"],
    },
    budget: { enabled: true, max_tokens_per_plan: 2_000_000, max_escalations_per_plan: 3, max_retries_per_lane: 2 },
    machine: {
      heavy_commands: 2,
      min_heavy_commands: 1,
      max_heavy_commands: 16,
      disks: [{ role: "project", volume: "C:", free_gb: 250 }],
      sccache: { found: false, path: null },
    },
  };
}

function sampleEndpoints(): EndpointDetailDto[] {
  return [
    {
      name: "openrouter",
      kind: "openrouter",
      base_url: "https://openrouter.ai/api/v1/",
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
      models: [
        { ...emptyModel("glm-4.6-flash"), price: { input_per_1m: 0.12, output_per_1m: 0.39, cached_per_1m: 0.012 } },
        emptyModel("glm-5.3-flash"),
        emptyModel("gpt-5.2"),
      ],
    },
    {
      name: "lmstudio",
      kind: "openai",
      base_url: "http://127.0.0.1:1234/v1/",
      has_api_key: false,
      max_context: null,
      max_output_tokens: null,
      max_concurrent: null,
      multimodal: false,
      supports_reasoning_effort: false,
      reasoning_effort: null,
      use_responses_api: false,
      supports_strict_schema: null,
      workspace_id: null,
      temperature: null,
      models: [emptyModel("qwen3-30b-a3b")],
    },
  ];
}

function makeTransport(overrides: Partial<ModelSettingsTransport> = {}) {
  const settings = sampleSettings();
  const handlers: ((event: EmbedderEvent) => void)[] = [];
  const base = {
    get: vi.fn(async () => structuredClone(settings)),
    save: vi.fn(async (section: ModelSettingsSection, value: unknown) => undefined),
    install: vi.fn(async () => undefined),
    onEmbedderEvent: vi.fn(async (handler: (event: EmbedderEvent) => void) => {
      handlers.push(handler);
      return () => {};
    }),
    hostStatus: vi.fn(async () => ({
      running: true,
      port: 8080,
      models: ["all-MiniLM-L6-v2", "jina-embeddings-v2-base-code"],
      windows: 2,
    })),
  };
  return { settings, handlers, transport: { ...base, ...overrides } as typeof base };
}

function page(overrides: Partial<ModelSettingsTransport> = {}) {
  const made = makeTransport(overrides);
  render(ModelsPage, { props: { transport: made.transport, endpoints: sampleEndpoints() } });
  return made;
}

describe("ModelsPage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("renders the compaction model, vision, selected embedder and budget from the snapshot", async () => {
    page();
    expect((await screen.findByLabelText("Compaction model") as HTMLInputElement).value).toBe("");
    expect((screen.getByLabelText("Vision model") as HTMLInputElement).value).toBe("openrouter/gpt-5.2");
    expect((screen.getByLabelText("Tokens per plan") as HTMLInputElement).value).toBe("2000000");
    const selected = screen.getByRole("radio", { name: "MiniLM — default 90 MB" }) as HTMLInputElement;
    expect(selected.checked).toBe(true);
    expect((screen.getByRole("radio", { name: /^BGE small en v1\.5/ }) as HTMLInputElement).checked).toBe(false);
  });

  it("shows the ready state of the selected embedder from the snapshot", async () => {
    const made = makeTransport();
    made.settings.embedding.status = "ready";
    made.settings.embedding.options[1].installed = true;
    render(ModelsPage, { props: { transport: made.transport, endpoints: sampleEndpoints() } });
    await screen.findByLabelText("Compaction model");
    expect(screen.queryByText("Status: Not installed")).toBeNull();
    expect(screen.getByText("Status: Ready")).toBeTruthy();
  });

  it("offers no per-task model inputs, only what Mnemo2 uses", async () => {
    page();
    const compaction = await screen.findByRole("region", { name: "Compaction" });
    expect(within(compaction).getByLabelText("Compaction model")).toBeTruthy();
    for (const gone of ["Planning", "Executing", "Bug fixing", "Reviewing"]) {
      expect(screen.queryByLabelText(gone)).toBeNull();
      expect(screen.queryByRole("textbox", { name: new RegExp(gone, "i") })).toBeNull();
    }
    expect(screen.getByText(/per-task model slots/)).toBeTruthy();
  });

  it("saves the compaction model and shows the reopen note", async () => {
    const made = page();
    await screen.findByLabelText("Compaction model");
    await fireEvent.input(screen.getByLabelText("Compaction model"), { target: { value: "lmstudio/qwen3-30b-a3b" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save compaction model" }));
    await waitFor(() => expect(made.transport.save).toHaveBeenCalledWith("models", {
      summarize: "lmstudio/qwen3-30b-a3b",
    }));
    expect(await screen.findByText("Applies after reopening the project.")).toBeTruthy();
  });

  it("sends null for a cleared compaction model", async () => {
    const made = page();
    await screen.findByLabelText("Compaction model");
    await fireEvent.input(screen.getByLabelText("Compaction model"), { target: { value: "openrouter/gpt-5.2" } });
    await fireEvent.click(screen.getByRole("button", { name: "Use the default for the compaction model" }));
    await fireEvent.click(screen.getByRole("button", { name: "Save compaction model" }));
    await waitFor(() => expect(made.transport.save).toHaveBeenCalled());
    const payload = made.transport.save.mock.calls[0][1] as TaskModels;
    expect(payload.summarize).toBeNull();
  });

  it("rejects a malformed model ref inline without saving", async () => {
    const made = page();
    await screen.findByLabelText("Compaction model");
    await fireEvent.input(screen.getByLabelText("Compaction model"), { target: { value: "no-slash" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save compaction model" }));
    expect(screen.getByText('Compaction model must be "endpoint/model"')).toBeTruthy();
    expect(made.transport.save).not.toHaveBeenCalled();
  });

  it("saves the vision model and clears it to null", async () => {
    const made = page();
    await screen.findByLabelText("Vision model");
    await fireEvent.input(screen.getByLabelText("Vision model"), { target: { value: "lmstudio/qwen3-30b-a3b" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save vision" }));
    await waitFor(() => expect(made.transport.save).toHaveBeenCalledWith("vision", "lmstudio/qwen3-30b-a3b"));
    await fireEvent.click(screen.getByRole("button", { name: "Use the default for Vision" }));
    await fireEvent.click(screen.getByRole("button", { name: "Save vision" }));
    await waitFor(() => expect(made.transport.save).toHaveBeenCalledWith("vision", null));
  });

  it("saves the default lead model chosen from the configured models", async () => {
    const made = page();
    const select = (await screen.findByRole("combobox", { name: "Default lead model" })) as HTMLSelectElement;
    expect(select.value).toBe("openrouter/gpt-5.2");
    expect([...select.options].map((option) => option.value)).toEqual([
      "openrouter/glm-4.6-flash",
      "openrouter/glm-5.3-flash",
      "openrouter/gpt-5.2",
      "lmstudio/qwen3-30b-a3b",
    ]);
    await fireEvent.change(select, { target: { value: "lmstudio/qwen3-30b-a3b" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save default model" }));
    await waitFor(() => expect(made.transport.save).toHaveBeenCalledWith("default", "lmstudio/qwen3-30b-a3b"));
  });

  it("warns when no default lead model is set and offers a choice", async () => {
    const made = makeTransport();
    made.settings.default_model = null;
    render(ModelsPage, { props: { transport: made.transport, endpoints: sampleEndpoints() } });
    const section = await screen.findByRole("region", { name: "Default lead model" });
    expect(within(section).getByRole("status").textContent).toContain("the lead cannot start");
    expect(within(section).getByRole("button", { name: "Save default model" })).toHaveProperty("disabled", true);
    await fireEvent.change(within(section).getByRole("combobox", { name: "Default lead model" }), {
      target: { value: "openrouter/gpt-5.2" },
    });
    await fireEvent.click(within(section).getByRole("button", { name: "Save default model" }));
    await waitFor(() => expect(made.transport.save).toHaveBeenCalledWith("default", "openrouter/gpt-5.2"));
  });

  it("warns under the Vision field when the saved model cannot serve", async () => {
    const made = makeTransport();
    const warning =
      "Vision endpoint 'gemini' is not in endpoints.toml, so workers and agents have no image tools.";
    made.settings.vision_warning = warning;
    render(ModelsPage, { props: { transport: made.transport, endpoints: sampleEndpoints() } });
    const vision = await screen.findByRole("region", { name: "Vision" });
    expect(within(vision).getByRole("status").textContent).toBe(warning);
  });

  it("shows no vision warning when the saved model resolves", async () => {
    page();
    await screen.findByLabelText("Vision model");
    expect(within(screen.getByRole("region", { name: "Vision" })).queryByRole("status")).toBeNull();
  });

  it("saves the embeddings selection and names the reopen note", async () => {
    const made = page();
    await screen.findByText("Embeddings");
    await fireEvent.click(screen.getByRole("radio", { name: "Nomic embed text v1.5 273 MB" }));
    await fireEvent.click(screen.getByRole("button", { name: "Save embeddings" }));
    await waitFor(() => expect(made.transport.save).toHaveBeenCalledWith("embedding", "nomic-embed-text-v1.5"));
    expect(await screen.findByText(/a fresh download is used from the next reopen/)).toBeTruthy();
  });

  it("names what each embedding model is for and shows the shared host", async () => {
    page();
    const embeddings = await screen.findByRole("region", { name: "Embeddings" });
    expect(
      within(embeddings).getByText(/Memory model: finds related memory by meaning — specs, decisions, bugs and HOW records, plan, review and backlog summaries; also matches routing and failure-triage examples\./),
    ).toBeTruthy();
    expect(
      within(embeddings).getByText(/Code-search model: jina-embeddings-v2-base-code — finds code by meaning for find_code\./),
    ).toBeTruthy();
    expect(
      within(embeddings).getByText(
        "Shared model host: running on port 8080, serving all-MiniLM-L6-v2, jina-embeddings-v2-base-code, used by 2 windows",
      ),
    ).toBeTruthy();
  });

  it("installs the drafted model, streams the progress bar and turns the status Ready", async () => {
    const made = page();
    await screen.findByText("Status: Not installed");
    await fireEvent.click(screen.getByRole("button", { name: "Install" }));
    expect(made.transport.install).toHaveBeenCalledWith("all-MiniLM-L6-v2");
    made.handlers[0]({ type: "progress", step: "embedder_model", label: "Downloading MiniLM", fraction: 0.62 });
    const bar = await screen.findByRole("progressbar");
    expect(bar.getAttribute("aria-valuenow")).toBe("62");
    expect(screen.getByText("Downloading MiniLM")).toBeTruthy();
    made.settings.embedding.status = "ready";
    made.settings.embedding.options[1].installed = true;
    made.handlers[0]({ type: "done", step: "embedder_model" });
    await screen.findByText("Status: Ready");
    expect(screen.queryByRole("progressbar")).toBeNull();
  });

  it("keeps an unsaved compaction edit across the install refresh", async () => {
    const made = page();
    await screen.findByLabelText("Compaction model");
    await fireEvent.input(screen.getByLabelText("Compaction model"), { target: { value: "lmstudio/qwen3-30b-a3b" } });
    made.settings.embedding.status = "ready";
    made.settings.embedding.options[1].installed = true;
    made.handlers[0]({ type: "done", step: "embedder_model" });
    await screen.findByText("Status: Ready");
    expect((screen.getByLabelText("Compaction model") as HTMLInputElement).value).toBe("lmstudio/qwen3-30b-a3b");
  });

  it("shows a failed install inline", async () => {
    const made = page();
    await screen.findByText("Status: Not installed");
    made.handlers[0]({ type: "failed", step: "embedder_model", error: "disk full" });
    expect(await screen.findByText("disk full")).toBeTruthy();
  });

  it("saves budget caps with the enabled toggle", async () => {
    const made = page();
    await screen.findByLabelText("Tokens per plan");
    await fireEvent.click(screen.getByLabelText("Enforce budget caps"));
    await fireEvent.input(screen.getByLabelText("Tokens per plan"), { target: { value: "1500000" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save budget" }));
    await waitFor(() =>
      expect(made.transport.save).toHaveBeenCalledWith("budget", {
        enabled: false,
        max_tokens_per_plan: 1_500_000,
        max_escalations_per_plan: 3,
        max_retries_per_lane: 2,
      }),
    );
  });

  it("rejects an invalid cap inline without saving", async () => {
    const made = page();
    await screen.findByLabelText("Tokens per plan");
    await fireEvent.input(screen.getByLabelText("Tokens per plan"), { target: { value: "lots" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save budget" }));
    expect(screen.getByText("Tokens per plan must be a whole number")).toBeTruthy();
    expect(made.transport.save).not.toHaveBeenCalled();
  });

  it("shows the load error when the snapshot fails", async () => {
    page({ get: vi.fn(async () => Promise.reject("config unreadable")) });
    expect(await screen.findByText("config unreadable")).toBeTruthy();
  });
});