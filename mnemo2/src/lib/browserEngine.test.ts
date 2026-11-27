import { describe, expect, it, vi } from "vitest";
import {
  BROWSER_EVENT_CHANNEL,
  BROWSER_OPEN_CHANNEL,
  createBrowserTransport,
  createTauriBrowserTransport,
  type BrowserRect,
  type BrowserSnapshot,
  type BrowserTransport,
} from "./browserEngine";

const RECT: BrowserRect = { x: 10, y: 20, width: 800, height: 600 };
const SNAPSHOT: BrowserSnapshot = {
  supported: true,
  url: "https://example.com/",
  title: "Example",
  loading: false,
};

/** Every request/response method; the two `listen` methods have their own tests. */
type CommandMethod = Exclude<keyof BrowserTransport, "onEvent" | "onOpenRequest">;

interface CommandCase {
  args: unknown[];
  command: string;
  /** The exact IPC payload; absent when the command takes none. */
  payload?: Record<string, unknown>;
}

/**
 * One row per request/response method, keyed by the transport's own method
 * union: a newly added browser command fails to compile until its row — and so
 * its IPC name and arguments — exists.
 */
const COMMANDS: Record<CommandMethod, CommandCase> = {
  supported: { args: [], command: "browser_supported" },
  snapshot: { args: [], command: "browser_snapshot" },
  ensure: {
    args: [RECT, "https://example.com/docs"],
    command: "browser_ensure",
    payload: { ...RECT, url: "https://example.com/docs" },
  },
  navigate: {
    args: ["https://example.com/docs"],
    command: "browser_navigate",
    payload: { url: "https://example.com/docs" },
  },
  history: { args: ["forward"], command: "browser_history", payload: { direction: "forward" } },
  reload: { args: [], command: "browser_reload" },
  setRect: { args: [RECT], command: "browser_set_rect", payload: { ...RECT } },
  setVisible: {
    args: [true, 7],
    command: "browser_set_visible",
    payload: { visible: true, seq: 7 },
  },
  overlay: { args: [true], command: "browser_overlay", payload: { enter: true } },
  close: { args: [], command: "browser_close" },
  openExternal: {
    args: ["https://example.com/docs"],
    command: "browser_open_external",
    payload: { url: "https://example.com/docs" },
  },
};

type EnvelopeHandler = (event: { payload: BrowserSnapshot }) => void;

/** Bindings that record the listen registrations and answer every invoke. */
function bindings() {
  const invoke = vi.fn(async () => SNAPSHOT);
  const listened: { channel: string; handler: EnvelopeHandler }[] = [];
  const unlisten = vi.fn();
  const listen = vi.fn(async (channel: string, handler: EnvelopeHandler) => {
    listened.push({ channel, handler });
    return unlisten;
  });
  return { invoke, listen, listened, unlisten };
}

function transportOf(b: ReturnType<typeof bindings>): BrowserTransport {
  return createTauriBrowserTransport({ invoke: b.invoke as never, listen: b.listen as never });
}

describe("browserEngine commands", () => {
  it.each(Object.entries(COMMANDS))(
    "%s sends its own native command and arguments",
    async (method: string, row: CommandCase) => {
      const b = bindings();
      const transport = transportOf(b);
      const call = transport[method as CommandMethod] as (
        ...args: unknown[]
      ) => Promise<unknown>;

      await call(...row.args);

      if (row.payload === undefined) {
        expect(b.invoke).toHaveBeenCalledWith(row.command);
      } else {
        expect(b.invoke).toHaveBeenCalledWith(row.command, row.payload);
      }
      expect(b.invoke).toHaveBeenCalledTimes(1);
    },
  );

  it("sends a null sequence for a setVisible without one, so it can never outrank a newer request", async () => {
    const b = bindings();

    await transportOf(b).setVisible(false);

    expect(b.invoke).toHaveBeenCalledWith("browser_set_visible", { visible: false, seq: null });
  });

  it("rejects with the native error unchanged", async () => {
    const b = bindings();
    const failure = new Error("browser_navigate failed: WebView2 is gone");
    b.invoke.mockRejectedValueOnce(failure);

    await expect(transportOf(b).navigate("https://example.com/docs")).rejects.toBe(failure);
  });
});

describe("browserEngine events", () => {
  it("forwards pane events, not the Tauri envelope", async () => {
    const b = bindings();
    const handler = vi.fn();

    const unlisten = await transportOf(b).onEvent(handler);

    expect(b.listened[0]?.channel).toBe(BROWSER_EVENT_CHANNEL);
    b.listened[0]?.handler({ payload: SNAPSHOT });
    expect(handler).toHaveBeenCalledWith(SNAPSHOT);
    expect(unlisten).toBe(b.unlisten);
  });

  it("forwards open requests on the pane's own channel", async () => {
    const b = bindings();
    const handler = vi.fn();

    await transportOf(b).onOpenRequest(handler);

    expect(b.listened[0]?.channel).toBe(BROWSER_OPEN_CHANNEL);
    b.listened[0]?.handler({ payload: SNAPSHOT });
    expect(handler).toHaveBeenCalledWith(SNAPSHOT);
  });

  it("is null in a plain browser so the tab falls back to the web page", () => {
    expect(createBrowserTransport()).toBeNull();
  });
});
