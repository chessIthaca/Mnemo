import { afterEach, describe, expect, it, vi } from "vitest";
import {
  canConnect,
  createClaudeCodeTransport,
  manualCommands,
  type ClaudeCodeStatus,
} from "./claudeCode";

const shell = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: shell.invoke }));

/** The snapshot a healthy install reports before the plugin is registered. */
function status(overrides: Partial<ClaudeCodeStatus> = {}): ClaudeCodeStatus {
  return {
    helper_path: "C:\\Users\\me\\.mnemo\\bin\\mnemo2-mcp.exe",
    plugin_dir: "C:\\Users\\me\\.mnemo\\claude-plugin",
    cli_path: "C:\\Users\\me\\AppData\\Local\\Programs\\claude\\claude.exe",
    marketplace: "missing",
    marketplace_path: null,
    plugin_installed: false,
    plugin_version: null,
    error: null,
    ...overrides,
  };
}

describe("manualCommands", () => {
  it("quotes the plugin folder in the marketplace add command and installs the plugin second", () => {
    const commands = manualCommands("C:\\Users\\me\\.mnemo\\claude-plugin");

    expect(commands[0]).toBe('claude plugin marketplace add "C:\\Users\\me\\.mnemo\\claude-plugin"');
    expect(commands[1]).toBe("claude plugin install mnemo@mnemo");
    expect(commands).toHaveLength(2);
  });
});

describe("canConnect", () => {
  it("allows Connect with the helper, the CLI and no marketplace", () => {
    expect(canConnect(status())).toBe(true);
  });

  it("allows Connect when Mnemo2's own marketplace is already registered", () => {
    expect(canConnect(status({ marketplace: "mnemo2" }))).toBe(true);
  });

  it("refuses Connect without the helper", () => {
    expect(canConnect(status({ helper_path: null }))).toBe(false);
  });

  it("refuses Connect without the CLI", () => {
    expect(canConnect(status({ cli_path: null }))).toBe(false);
  });

  it("refuses Connect when another mnemo marketplace is registered", () => {
    expect(canConnect(status({ marketplace: "other", marketplace_path: "C:\\Mnemo" }))).toBe(false);
  });

  it("refuses Connect when the GitHub marketplace is registered", () => {
    expect(
      canConnect(
        status({
          marketplace: "published",
          marketplace_path: "C:\\Users\\me\\.claude\\plugins\\marketplaces\\mnemo",
        }),
      ),
    ).toBe(false);
  });
});

describe("createClaudeCodeTransport", () => {
  afterEach(() => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    shell.invoke.mockReset();
  });

  /** Pretend the page runs inside the desktop shell's WebView. */
  function enterDesktopShell(): void {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  }

  it("is null in a plain browser", () => {
    expect(createClaudeCodeTransport()).toBeNull();
    expect(shell.invoke).not.toHaveBeenCalled();
  });

  it("reads the status through claude_code_status", async () => {
    enterDesktopShell();
    const installed = status({ plugin_installed: true, plugin_version: "2.1.0" });
    shell.invoke.mockResolvedValue(installed);

    const transport = createClaudeCodeTransport();
    if (!transport) throw new Error("the desktop shell must expose the Claude Code transport");

    await expect(transport.status()).resolves.toEqual(installed);
    expect(shell.invoke).toHaveBeenCalledWith("claude_code_status");
  });

  it("runs Connect through claude_code_connect", async () => {
    enterDesktopShell();
    const result = {
      ok: true,
      message: "connected",
      steps: [{ command: "claude plugin install mnemo@mnemo", ok: true, output: "" }],
    };
    shell.invoke.mockResolvedValue(result);

    const transport = createClaudeCodeTransport();
    if (!transport) throw new Error("the desktop shell must expose the Claude Code transport");

    await expect(transport.connect()).resolves.toEqual(result);
    expect(shell.invoke).toHaveBeenCalledWith("claude_code_connect");
  });
});
