import { afterEach, describe, expect, it, vi } from "vitest";
import { probeMnemo2Host } from "./runtime";

/** Pretend the page runs inside a Tauri WebView (the host, or any other one). */
function enterTauriWebView(): void {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
}

describe("probeMnemo2Host", () => {
  afterEach(() => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("accepts only the Mnemo2 host's own pong", async () => {
    enterTauriWebView();
    const invoker = vi.fn(async () => "pong");

    await expect(probeMnemo2Host(invoker as never)).resolves.toBe(true);
    expect(invoker).toHaveBeenCalledWith("mnemo2_host_ping");
  });

  it("treats any other answer as another app's WebView", async () => {
    enterTauriWebView();
    const invoker = vi.fn(async () => "");

    await expect(probeMnemo2Host(invoker as never)).resolves.toBe(false);
    expect(invoker).toHaveBeenCalledWith("mnemo2_host_ping");
  });

  it("treats a refused handshake as not-Mnemo2 instead of failing the page", async () => {
    enterTauriWebView();
    const invoker = vi.fn(async () => {
      throw new Error("Command mnemo2_host_ping not allowed by ACL");
    });

    await expect(probeMnemo2Host(invoker as never)).resolves.toBe(false);
  });

  it("never sends the handshake from a plain browser", async () => {
    const invoker = vi.fn(async () => "pong");

    await expect(probeMnemo2Host(invoker as never)).resolves.toBe(false);
    expect(invoker).not.toHaveBeenCalled();
  });
});
