import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { describe, expect, it, vi } from "vitest";
import type { McpServer, McpSettings, McpTestResult, McpTransport } from "../lib/mcpSettings";
import McpPage from "./McpPage.svelte";

/**
 * McpPage — the server list, the add/edit form, Remove/Enabled list edits,
 * Save, Discard and Test. The transport is faked; these tests prove what a
 * user can do and see: an invalid draft is refused inline and never joins the
 * list, a global draft a project twin would hide is refused inline, Remove is
 * a working-list edit Save writes, a failed save keeps the edited list, Test
 * runs only on a saved server and reports its tools, and the live lead's
 * per-server connection state (with its failure reason) shows on the row.
 */

/** One server of the merged list. */
function server(over: Partial<McpServer> & { name: string }): McpServer {
  const { name, ...rest } = over;
  return {
    name,
    enabled: true,
    command: "npx",
    args: ["-y", "server"],
    url: undefined,
    env: [],
    headers_env: {},
    auth: undefined,
    client_id: undefined,
    scopes: [],
    trusted: false,
    idle_timeout_secs: undefined,
    source: "global",
    ...rest,
  };
}

/** A snapshot over the given servers. */
function settings(servers: McpServer[], over: Partial<McpSettings> = {}): McpSettings {
  return { servers, project_open: true, live_lead: false, statuses: [], ...over };
}

/** A copy of a server the transport may keep (the list arriving from the page is a $state proxy). */
function copyServer(server: McpServer): McpServer {
  return {
    ...server,
    args: [...server.args],
    env: [...server.env],
    scopes: [...server.scopes],
    headers_env: { ...server.headers_env },
  };
}

/** A transport over an in-memory snapshot, with spies on save and test. */
function makeTransport(initial: McpServer[], over: Partial<McpSettings> = {}) {
  let stored = settings(initial, over);
  const get = vi.fn(async (): Promise<McpSettings> => structuredClone(stored));
  const save = vi.fn(async (servers: McpServer[]): Promise<McpSettings> => {
    stored = { ...stored, servers: servers.map(copyServer) };
    return structuredClone(stored);
  });
  const test = vi.fn(
    async (name: string): Promise<McpTestResult> => ({
      name,
      ok: true,
      tool_count: 2,
      tool_names: ["read", "write"],
      error: null,
    } as McpTestResult),
  );
  const transport: McpTransport = { get, save, test };
  return { transport, get, save, test, stored: () => stored };
}

/** Render the page and wait for the server list to land. */
async function page(initial: McpServer[], over: Partial<McpSettings> = {}) {
  const made = makeTransport(initial, over);
  render(McpPage, { props: { transport: made.transport } });
  await screen.findByRole("region", { name: "MCP servers" });
  return made;
}

/** One server row, found by its name (the editor headings repeat names). */
function serverRow(name: string): HTMLElement {
  const rows = within(screen.getByRole("region", { name: "MCP servers" })).getAllByRole("listitem");
  const row = rows.find((candidate) => candidate.querySelector(".server-name")?.textContent === name);
  if (!row) throw new Error(`no server row named ${name}`);
  return row;
}

/** Open the add form and fill name/command for a stdio server. */
async function fillAddForm(name: string, command = "npx"): Promise<HTMLElement> {
  await fireEvent.click(screen.getByRole("button", { name: "Add server" }));
  const editor = await screen.findByRole("region", { name: "Server editor" });
  await fireEvent.input(within(editor).getByRole("textbox", { name: "Name" }), {
    target: { value: name },
  });
  await fireEvent.input(within(editor).getByRole("textbox", { name: "Command" }), {
    target: { value: command },
  });
  return editor;
}

describe("McpPage server list", () => {
  it("refuses an invalid draft inline and lets a fixed one join the list", async () => {
    const made = await page([server({ name: "fs" })]);
    const editor = await fillAddForm("bad name");

    await fireEvent.click(within(editor).getByRole("button", { name: "Add to list" }));

    expect((await screen.findByRole("alert")).textContent).toContain(
      "A server name must not contain spaces.",
    );
    expect(screen.queryByText("bad name"), "the refused draft never joins the list").toBeNull();

    await fireEvent.input(within(editor).getByRole("textbox", { name: "Name" }), {
      target: { value: "github" },
    });
    await fireEvent.click(within(editor).getByRole("button", { name: "Add to list" }));

    expect(await screen.findByText("github")).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Server editor" })).toBeNull();
    await fireEvent.click(screen.getByRole("button", { name: "Save servers" }));
    await waitFor(() => expect(made.save).toHaveBeenCalledTimes(1));
    expect(made.save.mock.calls[0][0].map((entry) => entry.name)).toEqual(["fs", "github"]);
    expect(await screen.findByText("Saved. Applies the next time a project opens.")).toBeTruthy();
  });

  it("refuses a global draft that a project twin would hide", async () => {
    await page([server({ name: "github", source: "project" })]);
    const editor = await fillAddForm("github");

    await fireEvent.click(within(editor).getByRole("button", { name: "Add to list" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("would hide this global one");
    expect(within(screen.getByRole("region", { name: "MCP servers" })).getAllByRole("listitem")).toHaveLength(1);
  });

  it("removing a server is a list edit that Save writes", async () => {
    const made = await page([server({ name: "fs" })]);
    const save = screen.getByRole("button", { name: "Save servers" }) as HTMLButtonElement;
    expect(save.disabled, "nothing is dirty yet").toBe(true);

    await fireEvent.click(within(serverRow("fs")).getByRole("button", { name: "Remove" }));

    expect(within(screen.getByRole("region", { name: "MCP servers" })).queryAllByRole("listitem")).toHaveLength(0);
    expect((screen.getByRole("button", { name: "Save servers" }) as HTMLButtonElement).disabled).toBe(false);
    await fireEvent.click(screen.getByRole("button", { name: "Save servers" }));
    await waitFor(() => expect(made.save).toHaveBeenCalledWith([]));
    expect(await screen.findByText("No servers configured yet — add one below.")).toBeTruthy();
  });

  it("a failed save keeps the edited list and shows the reason", async () => {
    const made = await page([server({ name: "fs" })]);
    const enabled = within(serverRow("fs")).getByRole("checkbox", { name: "Enabled" }) as HTMLInputElement;
    await fireEvent.click(enabled);
    expect(enabled.checked).toBe(false);
    made.save.mockRejectedValueOnce("mcp.toml is read-only");

    await fireEvent.click(screen.getByRole("button", { name: "Save servers" }));

    expect((await screen.findByRole("alert")).textContent).toContain("mcp.toml is read-only");
    expect(serverRow("fs")).toBeTruthy();
    expect(
      (within(serverRow("fs")).getByRole("checkbox", { name: "Enabled" }) as HTMLInputElement).checked,
      "the refused edit is still there to retry",
    ).toBe(false);
    expect((screen.getByRole("button", { name: "Save servers" }) as HTMLButtonElement).disabled).toBe(false);
  });
});

describe("McpPage Test", () => {
  it("tests only a saved server and reports the tools it advertises", async () => {
    const made = await page([server({ name: "fs" })]);
    await fireEvent.click(within(serverRow("fs")).getByRole("button", { name: "Test" }));

    await waitFor(() => expect(made.test).toHaveBeenCalledWith("fs"));
    expect((await within(serverRow("fs")).findByRole("status")).textContent).toBe("2 tools: read, write");

    await fillAddForm("newone");
    await fireEvent.click(
      within(await screen.findByRole("region", { name: "Server editor" })).getByRole("button", {
        name: "Add to list",
      }),
    );
    await fireEvent.click(within(serverRow("newone")).getByRole("button", { name: "Test" }));

    expect((await within(serverRow("newone")).findByRole("status")).textContent).toContain(
      "Save the list first, then test",
    );
    expect(made.test).toHaveBeenCalledTimes(1);
  });
});

describe("McpPage live status", () => {
  it("shows each saved server's connection state and the failure reason", async () => {
    await page(
      [server({ name: "fs" }), server({ name: "gh", command: "gh-mcp" })],
      {
        live_lead: true,
        statuses: [
          { name: "fs", connected: true, tool_count: 1, restarts: 0 },
          { name: "gh", connected: false, tool_count: 0, last_error: "spawn gh-mcp ENOENT", restarts: 2 },
        ],
      },
    );

    expect(within(serverRow("fs")).getByText("Connected · 1 tool")).toBeTruthy();
    expect(within(serverRow("gh")).getByText("Connection failed")).toBeTruthy();
    expect(within(serverRow("gh")).getByText("spawn gh-mcp ENOENT")).toBeTruthy();
  });
});
