import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BrowserSnapshot, BrowserTransport } from "./browserEngine";
import type { LeadTransport } from "./leadEngine";
import type { ProjectPreferences } from "./projectEngine";
import { actions, app, createInitialState } from "./store";
import { emptyProjectUsageView } from "./teamState";
import type { LeadSnapshot } from "./types";

/**
 * Regression: a Tauri WebView is not necessarily the Mnemo2 host.
 *
 * A Tauri WebView is not necessarily the Mnemo2 host: the dev UI opened in
 * another one (the in-app Browser pane, or another app's window) used to send
 * `project_pick_folder` to an IPC that never registered it — Tauri answered
 * `project_pick_folder not allowed by ACL` (the page origin is non-local
 * there, so the ACL check applies). The store must confirm the Mnemo2
 * handshake before invoking any command, and the team transport needs the same
 * gate.
 */
const host = vi.hoisted(() => ({
  handshake: false,
  pickCalls: 0,
  listCalls: 0,
  teamSubscriptions: 0,
  lead: null as LeadTransport | null,
  browser: null as BrowserTransport | null,
  preferences: null as ProjectPreferences | null,
}));

vi.mock("./runtime", () => ({
  isTauriRuntime: () => true,
  probeMnemo2Host: async () => host.handshake,
}));

vi.mock("./projectEngine", () => ({
  createProjectTransport: () => ({
    list: async () => {
      host.listCalls += 1;
      return [{ name: "picked", path: "C:/picked" }];
    },
    add: async (path: string) => ({ name: "picked", path }),
    pickFolder: async () => {
      host.pickCalls += 1;
      if (!host.handshake) {
        throw new Error("Command project_pick_folder not allowed by ACL");
      }
      return "C:/picked";
    },
    attach: async () => ({ conflict_pid: null, conflict_started_at: null }),
    preferences: async () => host.preferences,
  }),
}));

vi.mock("./leadEngine", () => ({ createLeadTransport: () => host.lead }));

vi.mock("./browserEngine", () => ({ createBrowserTransport: () => host.browser }));

vi.mock("./teamEngine", () => ({
  createTeamTransport: () => ({
    onEvent: async () => {
      host.teamSubscriptions += 1;
      return () => {};
    },
    snapshot: async () => ({ workers: [], slots: 0, active: 0, usage: emptyProjectUsageView() }),
    messages: async () => [],
    message: async () => {},
    dispatch: async () => {},
    stop: async () => {},
    pause: async () => {},
    resume: async () => {},
    compact: async () => {},
  }),
}));

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

/** The saved preferences a fresh project reports. */
function defaultPreferences(): ProjectPreferences {
  return {
    workbench_open: false,
    workbench_tab: "browser",
    workbench_width: 480,
    browser_url: "about:blank",
    diff_worker_id: null,
    board_width: null,
  };
}

/** The idle snapshot `lead_open` answers with. */
function leadSnapshot(): LeadSnapshot {
  return {
    generation: 1,
    model: "test/scripted-a",
    model_id: "scripted-a",
    models: [{ endpoint: "test", model: "scripted-a", spec: "test/scripted-a", is_default: true }],
    default_model: "test/scripted-a",
    transcript: { messages: [] },
    plan: null,
    used_tokens: 0,
    max_tokens: 100_000,
    pending: null,
    busy: false,
  };
}

/** A native lead that opens and answers snapshots but refuses every prompt. */
function refusingLead(): LeadTransport {
  const open = vi.fn(async () => leadSnapshot());
  return {
    probe: async () => true,
    open,
    snapshot: open,
    prompt: async () => {
      throw new Error("the lead instance is busy");
    },
    interrupt: async () => {},
    compact: async () => {},
    setModel: async () => leadSnapshot(),
    newConversation: async () => leadSnapshot(),
    approve: async () => {},
    answer: async () => {},
    close: async () => {},
    onEvent: async () => () => {},
  };
}

/** A pane whose navigate call fails the first time the test drives it. */
function failingBrowser(): { transport: BrowserTransport; navigate: ReturnType<typeof vi.fn> } {
  const idle: BrowserSnapshot = { supported: true, url: "about:blank", title: "", loading: false };
  const navigate = vi.fn(async (): Promise<BrowserSnapshot> => {
    throw new Error("WebView2 crashed");
  });
  const transport: BrowserTransport = {
    supported: async () => true,
    snapshot: async () => idle,
    ensure: async () => idle,
    navigate,
    history: async () => {},
    reload: async () => {},
    setRect: async () => {},
    setVisible: async () => {},
    overlay: async () => {},
    close: async () => {},
    openExternal: async () => {},
    onEvent: async () => () => {},
    onOpenRequest: async () => () => {},
  };
  return { transport, navigate };
}

beforeEach(() => {
  host.handshake = false;
  host.pickCalls = 0;
  host.listCalls = 0;
  host.teamSubscriptions = 0;
  host.lead = null;
  host.browser = null;
  host.preferences = defaultPreferences();
  app.set(createInitialState());
});

describe("project and team commands need the Mnemo2 host, not just any Tauri WebView", () => {
  it("refuses the folder picker on a foreign Tauri host", async () => {
    await actions.openFolder();

    expect(host.pickCalls).toBe(0);
    expect(host.listCalls).toBe(0);
    expect(get(app).toast?.message).toMatch(/native shell/i);
    expect(get(app).route).toBe("start");
  });

  it("opens the folder once the Mnemo2 host answers the handshake", async () => {
    host.handshake = true;

    await actions.openFolder();

    expect(host.pickCalls).toBe(1);
    expect(get(app).route).toBe("lead");
    expect(get(app).projectId).toBe("C:/picked");
  });

  it("gates the team transport on the same handshake", async () => {
    host.handshake = true;
    await actions.loadProjects();

    host.handshake = false;
    await actions.openProject("C:/picked");
    await settle();
    expect(host.teamSubscriptions).toBe(0);

    host.handshake = true;
    await actions.openProject("C:/picked");
    await settle();
    expect(host.teamSubscriptions).toBe(1);
  });
});

describe("a failed lead send keeps the draft and surfaces the error", () => {
  beforeEach(() => {
    host.handshake = true;
    host.lead = refusingLead();
  });

  it("rolls back the optimistic turn, keeps the typed draft and shows the refusal", async () => {
    await actions.loadProjects();
    await actions.openProject("C:/picked");
    actions.setLeadDraftText("keep this paragraph");

    const accepted = await actions.sendLeadMessage("review the build");

    expect(accepted).toBe(false);
    const state = get(app);
    expect(state.leadDraft.text).toBe("keep this paragraph");
    // The optimistic user turn was rolled back, so the refusal is never shown as delivered.
    expect(
      state.leadEntries.filter((entry) => entry.kind === "message" && entry.author === "user"),
    ).toEqual([]);
    expect(state.leadRuntime.status).toBe("error");
    expect(state.leadRuntime.busy).toBe(false);
    expect(state.leadRuntime.error).toMatch(/the lead instance is busy/);
    expect(state.toast?.message).toMatch(/the lead instance is busy/);
    expect(state.toast?.level).toBe("error");
  });
});

describe("a browser command failure leaves the pane addressable", () => {
  beforeEach(() => {
    host.handshake = true;
    host.browser = null;
  });

  it("surfaces the navigation error but keeps the address and lets a retry clear it", async () => {
    const browser = failingBrowser();
    host.browser = browser.transport;
    await actions.loadProjects();
    await actions.openProject("C:/picked");

    await actions.navigateBrowser("https://example.com/docs");

    let state = get(app);
    expect(state.workbenchOpen).toBe(true);
    expect(state.workbenchTab).toBe("browser");
    expect(state.browserUrl).toBe("https://example.com/docs");
    expect(state.browserError).toMatch(/WebView2 crashed/);

    // The address is still in state, so the next command retries on the same
    // pane instead of forcing the user to reopen the tab.
    browser.navigate.mockResolvedValue({
      supported: true,
      url: "https://example.com/docs",
      title: "Example",
      loading: false,
    });
    await actions.navigateBrowser("https://example.com/docs");

    state = get(app);
    expect(browser.navigate).toHaveBeenCalledTimes(2);
    expect(state.browserError).toBeNull();
    expect(state.workbenchTab).toBe("browser");
  });
});

describe("openProject restores the last workbench tab", () => {
  beforeEach(() => {
    host.handshake = true;
    host.preferences = {
      ...defaultPreferences(),
      workbench_open: true,
      workbench_tab: "graph",
      workbench_width: 560,
    };
  });

  it("reopens the saved tab at its saved width for a registered project", async () => {
    await actions.loadProjects();
    await actions.openProject("C:/picked");
    await settle();

    const state = get(app);
    expect(state.projectId).toBe("C:/picked");
    expect(state.workbenchOpen).toBe(true);
    expect(state.workbenchTab).toBe("graph");
    expect(state.workbenchWidth).toBe(560);
  });
});
