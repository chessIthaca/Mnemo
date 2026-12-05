import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import MemoryView from "./MemoryView.svelte";
import { actions } from "../lib/store";
import type {
  MemoryDetail,
  MemoryHit,
  MemoryListPage,
  MemoryListQuery,
  MemoryOverview,
  MemoryRow,
  MemoryTransport,
} from "../lib/memoryView";
import { ENGINE_STARTING } from "../lib/memoryView";
import type { MaintenanceEvent, MaintenanceOp, MaintenanceTransport } from "../lib/memoryMaintenance";

const mocks = vi.hoisted(() => ({
  transport: null as MemoryTransport | null,
  maintenance: null as MaintenanceTransport | null,
}));

// MemoryView builds its own transport on mount; the tests plant one instead.
vi.mock("../lib/memoryView", async (importOriginal) => {
  const original = await importOriginal<typeof import("../lib/memoryView")>();
  return { ...original, createMemoryTransport: () => mocks.transport };
});

// The upkeep transport is planted the same way: absent (null) unless a test
// wants the three actions, so every other test renders the tab unchanged.
vi.mock("../lib/memoryMaintenance", async (importOriginal) => {
  const original = await importOriginal<typeof import("../lib/memoryMaintenance")>();
  return { ...original, createMaintenanceTransport: () => mocks.maintenance };
});

function row(
  id: string,
  title: string,
  kind: string,
  createdAt: number,
  overrides: Partial<MemoryRow> = {},
): MemoryRow {
  return {
    id,
    title,
    kind,
    tier: kind === "how" ? "procedural" : "semantic",
    preview: `${title} — preview`,
    path: `.coding/knowledge/${kind}/2027-02-14-${id}.md`,
    created_at: createdAt,
    last_accessed_at: createdAt + 60,
    access_count: 3,
    strength: 0.9,
    superseded: false,
    quarantined: null,
    ...overrides,
  };
}

const SPEC = row("spec-store", "SPEC: the tab reads the store", "spec", 1_800_000_200);
const DECISION = row("decision-read-only", "DECISION: the tab is read-only", "decision", 1_800_000_100);
const HOW = row("how-run-tests", "HOW: run the workspace tests", "how", 1_800_000_000);

const ROWS = [SPEC, DECISION, HOW];

const DETAILS: Record<string, MemoryDetail> = {
  [SPEC.id]: {
    id: SPEC.id,
    title: SPEC.title,
    kind: "spec",
    tier: "semantic",
    markdown: "The tab renders what the agent's own tools read.\n\n## Why the store",
    path: SPEC.path,
    created: "2027-02-14",
    status: "live",
    superseded_by: null,
    quarantined: null,
    created_at: SPEC.created_at,
    last_accessed_at: SPEC.last_accessed_at,
    access_count: 9,
    strength: 0.9,
    links: ["spec/2027-02-09-knowledge-as-files"],
    evidence: "tests/memory_view.rs::reads_the_store",
    unconfirmed: false,
    backlinks: [DECISION],
  },
  [DECISION.id]: {
    id: DECISION.id,
    title: DECISION.title,
    kind: "decision",
    tier: "semantic",
    markdown: "A read surface cannot corrupt a corpus.",
    path: DECISION.path,
    created: "2027-02-13",
    status: "live",
    superseded_by: null,
    quarantined: null,
    created_at: DECISION.created_at,
    last_accessed_at: DECISION.last_accessed_at,
    access_count: 4,
    strength: 0.9,
    links: [],
    evidence: null,
    unconfirmed: true,
    backlinks: [],
  },
  [HOW.id]: {
    id: HOW.id,
    title: HOW.title,
    kind: "how",
    tier: "procedural",
    markdown: "Run `cargo test --workspace`.",
    path: HOW.path,
    created: "2027-02-12",
    status: "live",
    superseded_by: null,
    quarantined: null,
    created_at: HOW.created_at,
    last_accessed_at: HOW.last_accessed_at,
    access_count: 2,
    strength: 0.9,
    links: [],
    evidence: null,
    unconfirmed: false,
    backlinks: [],
  },
};

/** The Diagnostics card the tab reads. */
function overview(): MemoryOverview {
  return {
    available: true,
    reason: "",
    model_id: "bge-small-en-v1.5",
    dim: 384,
    configured_model: "bge-small-en-v1.5",
    fingerprints: [{ model: "bge-small-en-v1.5", dim: 384 }],
    fingerprint_matches: true,
    counts: { working: 128, episodic: 41, semantic: 214, procedural: 18, total: 401 },
    index: { authored_count: 386, derived_count: 15, last_built_at: 1_800_000_000 },
    embedder: "ready",
  };
}

/** A stand-in store that records the list queries the view makes. */
function plantedTransport(): MemoryTransport & { queries: MemoryListQuery[] } {
  const queries: MemoryListQuery[] = [];
  const hits = (rows: MemoryRow[], score: number): MemoryHit[] =>
    rows.map((entry, index) => ({ ...entry, score: Math.max(0.2, score - index * 0.1) }));
  return {
    queries,
    list: async (query = {}) => {
      queries.push(query);
      const kind = query.kind ?? "all";
      const matching = ROWS.filter(
        (entry) => kind === "all" || kind === "other" || entry.kind === kind,
      );
      const offset = query.offset ?? 0;
      const limit = query.limit ?? matching.length;
      const page: MemoryListPage = {
        rows: matching.slice(offset, offset + limit),
        offset,
        has_more: offset + limit < matching.length,
      };
      return page;
    },
    search: async (text) =>
      hits(ROWS.filter((entry) => entry.title.toLowerCase().includes(text.toLowerCase())), 0.93),
    read: async (id) => {
      const detail = DETAILS[id];
      if (!detail) throw new Error(`no record ${id}`);
      return detail;
    },
    backlinks: async (id) => DETAILS[id]?.backlinks ?? [],
    overview: async () => overview(),
    recallTest: async (_text, limit = 8) => hits(ROWS, 0.71).slice(0, limit),
  };
}

/** A planted upkeep transport: records the runs it was asked for, and holds
 * the event handler so a test can push `started` / `progress` / `done`. */
function plantedMaintenance() {
  const runs: MaintenanceOp[] = [];
  let handler: ((event: MaintenanceEvent) => void) | null = null;
  const transport: MaintenanceTransport = {
    run: async (op) => {
      runs.push(op);
    },
    onEvent: async (next) => {
      handler = next;
      return () => {};
    },
  };
  return {
    transport,
    runs,
    push: (event: MaintenanceEvent) => handler?.(event),
    subscribed: () => handler !== null,
  };
}

/** The list pane (the left column) and the reader. */
const listPane = () => screen.getByRole("complementary", { name: "Records" });
const reader = () => screen.getByRole("article", { name: "Record" });

describe("MemoryView", () => {
  beforeEach(() => {
    mocks.transport = plantedTransport();
    mocks.maintenance = null;
  });

  it("lists the records newest first and reads the newest one", async () => {
    render(MemoryView);

    await waitFor(() => expect(listPane().querySelectorAll("button.record-row")).toHaveLength(3));
    const titles = [...listPane().querySelectorAll("button.record-row")].map(
      (button) => button.querySelector(".record-title")?.textContent,
    );
    expect(titles).toEqual(["the tab reads the store", "the tab is read-only", "run the workspace tests"]);

    await waitFor(() => expect(reader()).toBeTruthy());
    const article = within(reader());
    expect(article.getByRole("heading", { level: 2, name: "the tab reads the store" })).toBeTruthy();
    expect(article.getByText(SPEC.path as string)).toBeTruthy();
    expect(article.getByText("2027-02-14")).toBeTruthy();
    expect(article.getByText("9 recalls")).toBeTruthy();
    expect(article.getByText("spec/2027-02-09-knowledge-as-files")).toBeTruthy();
    // The Markdown body is rendered, not printed: its heading is a real heading.
    expect(article.getByRole("heading", { level: 2, name: "Why the store" })).toBeTruthy();
  });

  it("shows how a record is known, and marks a claim that does not say", async () => {
    // Plan 373dec00 step 4: the reading pane carries the evidence line when
    // the record has one, and an UNCONFIRMED badge when it does not.
    render(MemoryView);
    await waitFor(() => expect(reader()).toBeTruthy());
    const article = within(reader());
    expect(
      article.getByText("Evidence: tests/memory_view.rs::reads_the_store"),
    ).toBeTruthy();
    expect(article.queryByText("UNCONFIRMED")).toBeNull();

    // The DECISION record states no evidence at all.
    const decisionRow = [...listPane().querySelectorAll("button.record-row")].find((button) =>
      button.querySelector(".record-title")?.textContent?.includes("the tab is read-only"),
    ) as HTMLButtonElement;
    await fireEvent.click(decisionRow);
    await waitFor(() =>
      expect(article.getByRole("heading", { level: 2, name: "the tab is read-only" })).toBeTruthy(),
    );
    expect(article.getByText("UNCONFIRMED")).toBeTruthy();
    expect(article.queryByText(/^Evidence: /)).toBeNull();
  });

  it("opens a backlinked record when it is clicked", async () => {
    render(MemoryView);
    await waitFor(() => expect(reader()).toBeTruthy());

    const backlink = within(within(reader()).getByRole("region", { name: "Backlinks" })).getByRole(
      "button",
    );
    await fireEvent.click(backlink);

    await waitFor(() =>
      expect(
        within(reader()).getByRole("heading", { level: 2, name: "the tab is read-only" }),
      ).toBeTruthy(),
    );
    expect(within(reader()).getByText("A read surface cannot corrupt a corpus.")).toBeTruthy();
  });

  it("filters the list with the type chips", async () => {
    const transport = plantedTransport();
    mocks.transport = transport;
    render(MemoryView);
    await waitFor(() => expect(within(listPane()).getByText("the tab reads the store")).toBeTruthy());

    await fireEvent.click(screen.getByRole("button", { name: "Decision" }));

    await waitFor(() => expect(within(listPane()).queryByText("the tab reads the store")).toBeNull());
    expect(within(listPane()).getByText("the tab is read-only")).toBeTruthy();
    expect(transport.queries.at(-1)).toMatchObject({ kind: "decision", offset: 0 });
  });

  it("lists OpenSpec requirements under their own chip, with the spec file link and badge", async () => {
    const requirement = row(
      "openspec-1",
      "alpha / Workers report",
      "openspec",
      1_800_000_300,
      { path: ".coding/openspec/specs/alpha/spec.md" },
    );
    const transport = plantedTransport();
    const searches: Array<string | null | undefined> = [];
    transport.list = async (query = {}) => {
      transport.queries.push(query);
      const rows = query.kind === "openspec" ? [requirement] : ROWS;
      return { rows, offset: 0, has_more: false };
    };
    transport.search = async (_text, _limit, kind) => {
      searches.push(kind);
      return [{ ...requirement, score: 0.9 }];
    };
    transport.read = async (id) => ({
      ...DETAILS[SPEC.id],
      id,
      title: requirement.title,
      kind: "openspec",
      path: requirement.path,
    });
    mocks.transport = transport;
    render(MemoryView);
    await waitFor(() => expect(within(listPane()).getByText("the tab reads the store")).toBeTruthy());

    const labels = [...screen.getAllByRole("button")]
      .map((button) => button.textContent?.trim())
      .filter((text) => text === "Spec" || text === "OpenSpec");
    expect(labels).toEqual(["Spec", "OpenSpec"]);

    await fireEvent.click(screen.getByRole("button", { name: "OpenSpec" }));
    await waitFor(() => expect(within(listPane()).getByText("alpha / Workers report")).toBeTruthy());
    expect(transport.queries.at(-1)).toMatchObject({ kind: "openspec", offset: 0 });
    expect(within(listPane()).getByText("OPENSPEC")).toBeTruthy();
    expect(await within(reader()).findByText(".coding/openspec/specs/alpha/spec.md")).toBeTruthy();

    await fireEvent.input(screen.getByRole("searchbox", { name: "Search records" }), {
      target: { value: "workers" },
    });
    await waitFor(() => expect(searches).toEqual(["openspec"]));
  });

  it("says plainly that no OpenSpec requirements are indexed", async () => {
    const transport = plantedTransport();
    const list = transport.list;
    transport.list = async (query = {}) =>
      query.kind === "openspec" ? { rows: [], offset: 0, has_more: false } : list(query);
    mocks.transport = transport;
    render(MemoryView);
    await waitFor(() => expect(within(listPane()).getByText("the tab reads the store")).toBeTruthy());
    await fireEvent.click(screen.getByRole("button", { name: "OpenSpec" }));
    expect(await within(listPane()).findByText("No OpenSpec requirements are indexed yet.")).toBeTruthy();
  });

  it("searches the store from the search box and shows the hits", async () => {
    render(MemoryView);
    await waitFor(() => expect(within(listPane()).getByText("the tab reads the store")).toBeTruthy());

    await fireEvent.input(screen.getByRole("searchbox", { name: "Search records" }), {
      target: { value: "workspace" },
    });

    await waitFor(() => expect(within(listPane()).getByText("1 matching record")).toBeTruthy());
    expect(within(listPane()).getByText("run the workspace tests")).toBeTruthy();
    expect(within(listPane()).queryByText("the tab reads the store")).toBeNull();
  });

  it("keeps Diagnostics collapsed until it is opened, then shows the counts and ranks a recall", async () => {
    const { container } = render(MemoryView);
    await waitFor(() => expect(within(listPane()).getByText("the tab reads the store")).toBeTruthy());

    const details = container.querySelector("details.diagnostics") as HTMLDetailsElement;
    expect(details.open).toBe(false);

    await fireEvent.click(within(listPane()).getByText("Diagnostics"));

    await waitFor(() => expect(within(listPane()).getByText(/384 dims · ready/)).toBeTruthy());
    expect(within(listPane()).getByText(/128 working · 41 episodic/)).toBeTruthy();
    expect(within(listPane()).getByText(/386 authored · 15 derived/)).toBeTruthy();
    expect(within(listPane()).getByText("bge-small-en-v1.5 · 384")).toBeTruthy();

    const recall = screen.getByRole("searchbox", { name: "Recall test" });
    await fireEvent.input(recall, { target: { value: "why the store" } });
    await fireEvent.submit(recall.closest("form") as HTMLFormElement);

    await waitFor(() => expect(within(listPane()).getByText("0.71")).toBeTruthy());
    expect(within(listPane()).getByText(/0\.61/)).toBeTruthy();
  });

  it("explains that the tab needs the desktop app when no transport exists", async () => {
    mocks.transport = null;
    render(MemoryView);

    expect(await screen.findByText("The Memory tab is available in the desktop app.")).toBeTruthy();
    expect(screen.queryByRole("complementary", { name: "Records" })).toBeNull();
  });

  it("opens a plan record's path in the Plans tab", async () => {
    const transport = plantedTransport();
    transport.read = async (id) => ({ ...DETAILS[id], path: ".coding/plans/fc536488.md" });
    mocks.transport = transport;
    const openPath = vi.spyOn(actions, "openRepoPath").mockImplementation(() => {});
    try {
      render(MemoryView);
      await waitFor(() => expect(reader()).toBeTruthy());

      const path = await within(reader()).findByText(".coding/plans/fc536488.md");
      const button = path.closest("button") as HTMLButtonElement;
      expect(button.title).toBe("Open plan fc536488 in the Plans tab");
      await fireEvent.click(button);

      expect(openPath).toHaveBeenCalledWith({
        path: ".coding/plans/fc536488.md",
        line: null,
        kind: "plan",
        planId: "fc536488",
      });
    } finally {
      openPath.mockRestore();
    }
  });

  it("opens a record's own path in the Files tab", async () => {
    const openPath = vi.spyOn(actions, "openRepoPath").mockImplementation(() => {});
    try {
      render(MemoryView);
      await waitFor(() => expect(reader()).toBeTruthy());

      const path = await within(reader()).findByText(SPEC.path as string);
      const button = path.closest("button") as HTMLButtonElement;
      expect(button.title).toBe(`Open ${SPEC.path} in the Files tab`);
      await fireEvent.click(button);

      expect(openPath).toHaveBeenCalledWith({
        path: SPEC.path,
        line: null,
        kind: "file",
        planId: null,
      });
    } finally {
      openPath.mockRestore();
    }
  });

  it("opens a path named in the record's text at its line", async () => {
    const transport = plantedTransport();
    transport.read = async (id) => ({ ...DETAILS[id], markdown: "It edits `src/agent/turn.rs:4352` first." });
    mocks.transport = transport;
    const openPath = vi.spyOn(actions, "openRepoPath").mockImplementation(() => {});
    try {
      render(MemoryView);
      await waitFor(() => expect(within(reader()).getByText(/It edits/)).toBeTruthy());

      const inline = await waitFor(() => {
        const button = reader().querySelector<HTMLButtonElement>("button.md-path");
        expect(button).toBeTruthy();
        return button as HTMLButtonElement;
      });
      expect(inline.title).toBe("Open src/agent/turn.rs at line 4352 in the Files tab");
      await fireEvent.click(inline);

      expect(openPath).toHaveBeenCalledWith({
        path: "src/agent/turn.rs",
        line: 4352,
        kind: "file",
        planId: null,
      });
    } finally {
      openPath.mockRestore();
    }
  });

  it("leaves a link that is not a path as plain text", async () => {
    render(MemoryView);
    await waitFor(() => expect(reader()).toBeTruthy());

    const links = within(reader()).getByRole("region", { name: "Links" });
    const entry = within(links).getByText("spec/2027-02-09-knowledge-as-files");

    expect(entry.closest("button")).toBeNull();
  });

  // Plan d49ea4a6: the tab used to be blank while its first page was on the way.
  it("shows a spinner with what it waits for instead of a blank list", async () => {
    const transport = plantedTransport();
    let release: (page: MemoryListPage) => void = () => {};
    transport.list = () =>
      new Promise<MemoryListPage>((resolve) => {
        release = resolve;
      });
    mocks.transport = transport;
    render(MemoryView);

    // The pane keeps its "0 records" status line; the wait is the spinner block.
    const spinner = await waitFor(() => {
      const block = listPane().querySelector(".memory-loading");
      expect(block).toBeTruthy();
      return block as HTMLElement;
    });
    expect(within(spinner).getByText("Loading the project's memory…")).toBeTruthy();
    expect(listPane().querySelector(".spin")).toBeTruthy();
    expect(within(listPane()).queryByText("No record matches this filter.")).toBeNull();

    release({ rows: ROWS, offset: 0, has_more: false });
    await waitFor(() => expect(listPane().querySelectorAll("button.record-row")).toHaveLength(3));
    expect(listPane().querySelector(".memory-loading")).toBeNull();
  });

  it("says it is waiting for the project engine to start, then loads once it does", async () => {
    const transport = plantedTransport();
    const answers = transport.list.bind(transport);
    let attempts = 0;
    transport.list = async (query) => {
      attempts += 1;
      if (attempts <= 2) throw ENGINE_STARTING;
      return answers(query);
    };
    mocks.transport = transport;
    render(MemoryView);

    expect(await within(listPane()).findByText("Waiting for the project engine to start…")).toBeTruthy();
    expect(within(listPane()).queryByText("No record matches this filter.")).toBeNull();

    await waitFor(() => expect(listPane().querySelectorAll("button.record-row")).toHaveLength(3));
    expect(attempts).toBeGreaterThanOrEqual(3);
    expect(within(listPane()).queryByText("Waiting for the project engine to start…")).toBeNull();
  });

  it("shows the elapsed counter only after a wait passes a second", async () => {
    const transport = plantedTransport();
    transport.list = () => new Promise<MemoryListPage>(() => {});
    mocks.transport = transport;
    render(MemoryView);

    const spinner = await waitFor(() => {
      const block = listPane().querySelector(".memory-loading");
      expect(block).toBeTruthy();
      return block as HTMLElement;
    });
    expect(spinner.querySelector(".elapsed-time")).toBeNull();
    await waitFor(() => expect(spinner.querySelector(".elapsed-time")).toBeTruthy(), {
      timeout: 2500,
    });
  });

  /** Open Diagnostics and hand back its upkeep section. */
  async function openUpkeep(): Promise<HTMLElement> {
    await waitFor(() => expect(within(listPane()).getByText("the tab reads the store")).toBeTruthy());
    await fireEvent.click(within(listPane()).getByText("Diagnostics"));
    return waitFor(() => {
      const section = listPane().querySelector("section.maintenance") as HTMLElement | null;
      expect(section).toBeTruthy();
      return section as HTMLElement;
    });
  }

  it("shows the three upkeep actions in Diagnostics", async () => {
    const upkeep = plantedMaintenance();
    mocks.maintenance = upkeep.transport;
    render(MemoryView);

    const section = await openUpkeep();
    expect(within(section).getByText("Clean up memory")).toBeTruthy();
    expect(within(section).getByText("Rebuild search")).toBeTruthy();
    expect(within(section).getByText("Rebuild index")).toBeTruthy();
    expect(within(section).getByRole("button", { name: "Clean up" })).toBeTruthy();
    expect(within(section).getAllByRole("button", { name: "Rebuild" })).toHaveLength(2);
    await waitFor(() => expect(upkeep.subscribed()).toBe(true));
  });

  it("runs a cleanup and shows its result", async () => {
    const upkeep = plantedMaintenance();
    mocks.maintenance = upkeep.transport;
    const transport = plantedTransport();
    const overviewCalls = vi.fn(transport.overview);
    transport.overview = overviewCalls;
    mocks.transport = transport;
    render(MemoryView);

    const section = await openUpkeep();
    const cleanUp = within(section).getByRole("button", { name: "Clean up" }) as HTMLButtonElement;
    await fireEvent.click(cleanUp);
    expect(upkeep.runs).toEqual(["cleanup"]);

    const overviewReads = overviewCalls.mock.calls.length;
    upkeep.push({ type: "started", op: "cleanup" });
    upkeep.push({
      type: "progress",
      op: "cleanup",
      done: 1,
      total: 2,
      phase: "consolidating",
    });

    await waitFor(() => expect(within(section).getByText("consolidating 1/2")).toBeTruthy());
    expect(cleanUp.disabled).toBe(true);
    for (const button of within(section).getAllByRole("button")) {
      expect((button as HTMLButtonElement).disabled).toBe(true);
    }

    upkeep.push({
      type: "done",
      op: "cleanup",
      summary: "2 session(s) consolidated · 9 working row(s) removed · database compacted",
    });

    expect(await within(section).findByText(/2 session\(s\) consolidated/)).toBeTruthy();
    await waitFor(() => expect(cleanUp.disabled).toBe(false));
    // A finished run re-reads the Diagnostics card.
    await waitFor(() => expect(overviewCalls.mock.calls.length).toBeGreaterThan(overviewReads));
  });

  it("shows why a cleanup could not start", async () => {
    const upkeep = plantedMaintenance();
    upkeep.transport.run = async () => {
      throw "another memory maintenance run is still going";
    };
    mocks.maintenance = upkeep.transport;
    render(MemoryView);

    const section = await openUpkeep();
    await fireEvent.click(within(section).getByRole("button", { name: "Clean up" }));

    expect(
      await within(section).findByText("another memory maintenance run is still going"),
    ).toBeTruthy();
    expect((within(section).getByRole("button", { name: "Clean up" }) as HTMLButtonElement).disabled).toBe(
      false,
    );
  });
});
