import { describe, expect, it, vi } from "vitest";
import { createTauriProjectTransport } from "./projectEngine";

describe("projectEngine", () => {
  it("lists the real registry through project_list", async () => {
    const invoke = vi.fn(async () => [{ name: "demo", path: "C:/demo" }]);
    const transport = createTauriProjectTransport({ invoke: invoke as never });

    await expect(transport.list("C:/cfg")).resolves.toEqual([
      { name: "demo", path: "C:/demo" },
    ]);
    expect(invoke).toHaveBeenCalledWith("project_list", { configDir: "C:/cfg" });
  });

  it("registers a real folder through project_add", async () => {
    const invoke = vi.fn(async () => ({ name: "demo", path: "C:/demo" }));
    const transport = createTauriProjectTransport({ invoke: invoke as never });

    await expect(transport.add("C:/demo", null)).resolves.toEqual({
      name: "demo",
      path: "C:/demo",
    });
    expect(invoke).toHaveBeenCalledWith("project_add", {
      path: "C:/demo",
      configDir: null,
    });
  });

  it("opens the native folder picker through project_pick_folder", async () => {
    const invoke = vi.fn(async () => "C:/picked");
    const transport = createTauriProjectTransport({ invoke: invoke as never });

    await expect(transport.pickFolder()).resolves.toBe("C:/picked");
    expect(invoke).toHaveBeenCalledWith("project_pick_folder");
  });

  it("creates a project folder through project_create and returns its record", async () => {
    const invoke = vi.fn(async () => ({ name: "demo", path: "C:/repo/demo" }));
    const transport = createTauriProjectTransport({ invoke: invoke as never });

    await expect(transport.create("C:/repo", "demo", "C:/cfg")).resolves.toEqual({
      name: "demo",
      path: "C:/repo/demo",
    });
    expect(invoke).toHaveBeenCalledWith("project_create", {
      parent: "C:/repo",
      name: "demo",
      configDir: "C:/cfg",
    });
  });

  it("add rejects a duplicate path instead of reporting success", async () => {
    const invoke = vi.fn(async () => {
      throw new Error("a project with that path is already registered");
    });
    const transport = createTauriProjectTransport({ invoke: invoke as never });

    await expect(transport.add("C:/demo", null)).rejects.toThrow(/already registered/);
    expect(invoke).toHaveBeenCalledWith("project_add", { path: "C:/demo", configDir: null });
  });

  it("attach reports the other instance that already owns the folder", async () => {
    const invoke = vi.fn(async () => ({ conflict_pid: 4321, conflict_started_at: 1_787_000_000_000 }));
    const transport = createTauriProjectTransport({ invoke: invoke as never });

    await expect(transport.attach("C:/demo", true)).resolves.toEqual({
      conflict_pid: 4321,
      conflict_started_at: 1_787_000_000_000,
    });
    expect(invoke).toHaveBeenCalledWith("project_attach", {
      workspaceRoot: "C:/demo",
      allowConflict: true,
    });
  });

  it("cleanup reports which checkouts were removed and which were skipped", async () => {
    const invoke = vi.fn(async () => ({ removed: ["checkout-a"], skipped: ["checkout-b"] }));
    const transport = createTauriProjectTransport({ invoke: invoke as never });

    await expect(transport.cleanup("C:/demo")).resolves.toEqual({
      removed: ["checkout-a"],
      skipped: ["checkout-b"],
    });
    expect(invoke).toHaveBeenCalledWith("project_cleanup", {
      workspaceRoot: "C:/demo",
      configDir: null,
    });
  });
});
