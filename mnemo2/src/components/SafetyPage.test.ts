import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { describe, expect, it, vi } from "vitest";
import type { SafetySettings, SafetyTransport } from "../lib/safetySettings";
import SafetyPage from "./SafetyPage.svelte";

/**
 * SafetyPage — the approval mode, the project's auto-approve rules, and the
 * machine-global git commands that always ask, each on its own Save button.
 * These tests cover all three sections: the git list (what it shows, what a
 * save sends, the inline refusal of a malformed entry, Discard), the mode
 * (the risky no-prompt warning, the Current badge after a save, Discard) and
 * the rules (Add, the blank-field refusal, the saved list, a failed save that
 * keeps the edited rules for a retry).
 */

/** The stored snapshot the page opens on: asking mode, no rules, the default git list, file key storage. */
function snapshot(overrides: Partial<SafetySettings> = {}): SafetySettings {
  return {
    mode: "approve-each-action",
    rules: [],
    git_approval: ["merge", "push"],
    project_open: true,
    live_lead: true,
    keyStorage: "file",
    keychainSupported: true,
    unresolvedKeys: [],
    ...overrides,
  };
}

/** A transport over an in-memory snapshot, with a spy on the git save. */
function makeTransport(overrides: Partial<SafetySettings> = {}) {
  let stored = snapshot(overrides);
  const get = vi.fn(async () => structuredClone(stored));
  const saveMode = vi.fn(async (mode: SafetySettings["mode"]) => {
    stored = { ...stored, mode };
    return structuredClone(stored);
  });
  const saveRules = vi.fn(async (rules: SafetySettings["rules"]) => {
    stored = { ...stored, rules };
    return structuredClone(stored);
  });
  const saveGitApproval = vi.fn(async (operations: string[]) => {
    stored = { ...stored, git_approval: [...operations] };
    return structuredClone(stored);
  });
  const saveKeyStorage = vi.fn(async (storage: SafetySettings["keyStorage"]) => {
    stored = { ...stored, keyStorage: storage };
    return structuredClone(stored);
  });
  const transport = { get, saveMode, saveRules, saveGitApproval, saveKeyStorage } as SafetyTransport;
  return { transport, get, saveMode, saveRules, saveGitApproval, saveKeyStorage, stored: () => stored };
}

/** Render the page and wait for the snapshot to land. */
async function page(overrides: Partial<SafetySettings> = {}) {
  const made = makeTransport(overrides);
  render(SafetyPage, { props: { transport: made.transport } });
  await screen.findByRole("region", { name: "Git commands that always ask" });
  return made;
}

/** The git field (its label names it, unlike the section's same-named heading). */
function gitField(): HTMLInputElement {
  return screen.getByRole("textbox", { name: "Git commands that always ask" }) as HTMLInputElement;
}

/** The git section, so its Discard is not confused with the mode's or the rules'. */
function gitSection(): HTMLElement {
  return screen.getByRole("region", { name: "Git commands that always ask" });
}

/** The approval-mode section, so its Save and Discard are not confused with the others'. */
function modeSection(): HTMLElement {
  return screen.getByRole("region", { name: "Approval mode" });
}

/** The rules section, so its Save and Discard are not confused with the others'. */
function rulesSection(): HTMLElement {
  return screen.getByRole("region", { name: "Safety rules" });
}

/** The API-keys section, so its Save and Discard are not confused with the others'. */
function keysSection(): HTMLElement {
  return screen.getByRole("region", { name: "API keys" });
}

/** The key-storage radio for a choice, matched by the start of its label. */
function storageOption(section: HTMLElement, choice: "keys.toml" | "the OS keychain"): HTMLInputElement {
  const start = choice === "keys.toml" ? "keys\\.toml" : "the OS keychain";
  return within(section).getByRole("radio", { name: new RegExp(`^In ${start}`) }) as HTMLInputElement;
}

describe("SafetyPage git approval list", () => {
  it("shows the saved git list", async () => {
    await page();
    expect(gitField().value).toBe("merge, push");
  });

  it("saves an edited git list", async () => {
    const made = await page();
    await fireEvent.input(gitField(), { target: { value: "merge, push, rebase" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save git commands" }));

    await waitFor(() => expect(made.saveGitApproval).toHaveBeenCalledWith(["merge", "push", "rebase"]));
    expect(made.stored().git_approval).toEqual(["merge", "push", "rebase"]);
    expect(gitField().value).toBe("merge, push, rebase");
  });

  it("refuses a malformed entry inline", async () => {
    const made = await page();
    await fireEvent.input(gitField(), { target: { value: "push --force" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save git commands" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("--force");
    expect(made.saveGitApproval, "the invalid list never reaches the transport").not.toHaveBeenCalled();
  });

  it("shows Saved and clears dirty after saving the git list", async () => {
    await page();
    await fireEvent.input(gitField(), { target: { value: "merge, push, rebase" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save git commands" }));

    expect(await within(gitSection()).findByText(/Saved/)).toBeTruthy();
    expect((screen.getByRole("button", { name: "Save git commands" }) as HTMLButtonElement).disabled).toBe(true);
    expect((within(gitSection()).getByRole("button", { name: "Discard" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("discard restores the saved list", async () => {
    await page();
    await fireEvent.input(gitField(), { target: { value: "merge, push, rebase" } });
    expect(gitField().value).toBe("merge, push, rebase");

    await fireEvent.click(within(gitSection()).getByRole("button", { name: "Discard" }));
    expect(gitField().value).toBe("merge, push");
  });
});
describe("SafetyPage approval mode", () => {
  it("marks the no-prompt mode risky and moves the Current badge on save", async () => {
    const made = await page();
    const section = modeSection();
    const autonomous = within(section).getByRole("radio", { name: /Run without asking/ }) as HTMLInputElement;
    expect(autonomous.checked).toBe(false);
    expect(within(section).queryByRole("note")).toBeNull();

    await fireEvent.click(autonomous);

    expect(autonomous.checked).toBe(true);
    expect(within(section).getByRole("note").textContent).toContain("removes every approval prompt");
    await fireEvent.click(within(section).getByRole("button", { name: "Save mode" }));

    await waitFor(() => expect(made.saveMode).toHaveBeenCalledWith("autonomous"));
    await waitFor(() => expect(within(section).getByText("Current")).toBeTruthy());
    expect(
      await within(section).findByText("Saved. The lead's next action follows it — no restart."),
    ).toBeTruthy();
  });

  it("discard returns to the saved mode and withdraws the risky warning", async () => {
    await page();
    const section = modeSection();
    const autonomous = within(section).getByRole("radio", { name: /Run without asking/ }) as HTMLInputElement;
    await fireEvent.click(autonomous);
    expect(within(section).getByRole("note")).toBeTruthy();

    await fireEvent.click(within(section).getByRole("button", { name: "Discard" }));

    expect(autonomous.checked).toBe(false);
    expect(within(section).queryByRole("note")).toBeNull();
  });
});

describe("SafetyPage auto-approve rules", () => {
  it("refuses a blank tool inline and saves the checked rule list", async () => {
    const made = await page();
    const section = rulesSection();
    expect(within(section).getByText("No rules yet — every action the mode gates still asks.")).toBeTruthy();

    await fireEvent.click(within(section).getByRole("button", { name: "Add rule" }));
    await fireEvent.click(within(section).getByRole("button", { name: "Save rules" }));

    expect((await within(section).findByRole("alert")).textContent).toContain(
      "Enter the tool the rule applies to.",
    );
    expect(made.saveRules, "the invalid row never reaches the transport").not.toHaveBeenCalled();

    await fireEvent.input(within(section).getByRole("textbox", { name: "Rule 1 tool" }), {
      target: { value: "shell" },
    });
    await fireEvent.input(within(section).getByRole("textbox", { name: "Rule 1 pattern" }), {
      target: { value: "cargo test" },
    });
    await fireEvent.change(within(section).getByRole("combobox", { name: "Rule 1 kind" }), {
      target: { value: "command_class" },
    });
    await fireEvent.click(within(section).getByRole("button", { name: "Save rules" }));

    await waitFor(() =>
      expect(made.saveRules).toHaveBeenCalledWith([
        { tool: "shell", pattern: "cargo test", kind: "command_class" },
      ]),
    );
    expect(made.stored().rules).toEqual([{ tool: "shell", pattern: "cargo test", kind: "command_class" }]);
  });

  it("shows Saved and clears dirty after saving rules", async () => {
    await page();
    const section = rulesSection();
    await fireEvent.click(within(section).getByRole("button", { name: "Add rule" }));
    await fireEvent.input(within(section).getByRole("textbox", { name: "Rule 1 tool" }), {
      target: { value: "shell" },
    });
    await fireEvent.input(within(section).getByRole("textbox", { name: "Rule 1 pattern" }), {
      target: { value: "cargo test" },
    });
    await fireEvent.click(within(section).getByRole("button", { name: "Save rules" }));

    expect(await within(section).findByText(/Saved/)).toBeTruthy();
    expect((within(section).getByRole("button", { name: "Save rules" }) as HTMLButtonElement).disabled).toBe(true);
    expect((within(section).getByRole("button", { name: "Discard" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("a reload keeps an unsaved rule edit", async () => {
    const first = makeTransport({ rules: [{ tool: "shell", pattern: "cargo test", kind: "command_class" }] });
    const { rerender } = render(SafetyPage, { props: { transport: first.transport } });
    await screen.findByRole("region", { name: "Git commands that always ask" });
    const section = rulesSection();
    await fireEvent.input(within(section).getByRole("textbox", { name: "Rule 1 pattern" }), {
      target: { value: "my unsaved pattern" },
    });

    const second = makeTransport({ rules: [{ tool: "shell", pattern: "changed elsewhere", kind: "command_class" }] });
    await rerender({ transport: second.transport });
    await waitFor(() => expect(second.get).toHaveBeenCalled());
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect((within(rulesSection()).getByRole("textbox", { name: "Rule 1 pattern" }) as HTMLInputElement).value).toBe(
      "my unsaved pattern",
    );
    expect((within(rulesSection()).getByRole("button", { name: "Save rules" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("a failed save keeps the edited rules so they can be retried", async () => {
    const made = await page({ rules: [{ tool: "shell", pattern: "cargo test", kind: "command_class" }] });
    const section = rulesSection();
    const pattern = within(section).getByRole("textbox", { name: "Rule 1 pattern" }) as HTMLInputElement;
    await fireEvent.input(pattern, { target: { value: "cargo test *" } });
    made.saveRules.mockRejectedValueOnce("safety.toml is read-only");

    await fireEvent.click(within(section).getByRole("button", { name: "Save rules" }));

    expect((await within(section).findByRole("alert")).textContent).toContain("safety.toml is read-only");
    expect(
      (within(section).getByRole("textbox", { name: "Rule 1 pattern" }) as HTMLInputElement).value,
      "the refused edit is still there to retry",
    ).toBe("cargo test *");
    expect((within(section).getByRole("button", { name: "Save rules" }) as HTMLButtonElement).disabled).toBe(false);

    await fireEvent.click(within(section).getByRole("button", { name: "Save rules" }));

    await waitFor(() => expect(made.saveRules).toHaveBeenCalledTimes(2));
    expect(made.stored().rules).toEqual([{ tool: "shell", pattern: "cargo test *", kind: "command_class" }]);
  });
});

describe("SafetyPage key storage", () => {
  it("shows the saved key storage", async () => {
    await page({ keyStorage: "keychain" });
    const section = keysSection();

    expect(storageOption(section, "the OS keychain").checked, "the saved choice is the keychain").toBe(true);
    expect(storageOption(section, "keys.toml").checked).toBe(false);
    expect((within(section).getByRole("button", { name: "Save key storage" }) as HTMLButtonElement).disabled).toBe(
      true,
    );
  });

  it("saving the keychain option calls saveKeyStorage", async () => {
    const made = await page();
    const section = keysSection();

    await fireEvent.click(storageOption(section, "the OS keychain"));
    expect((within(section).getByRole("button", { name: "Save key storage" }) as HTMLButtonElement).disabled).toBe(
      false,
    );
    await fireEvent.click(within(section).getByRole("button", { name: "Save key storage" }));

    await waitFor(() => expect(made.saveKeyStorage).toHaveBeenCalledWith("keychain"));
    expect(made.stored().keyStorage, "the moved keys are the saved choice").toBe("keychain");
    expect(storageOption(section, "the OS keychain").checked).toBe(true);
    expect((await within(section).findByText(/Saved\./)).textContent).toContain("in the OS keychain");
    expect((within(section).getByRole("button", { name: "Save key storage" }) as HTMLButtonElement).disabled).toBe(
      true,
    );
    expect(made.saveMode, "the key move does not ride on a mode save").not.toHaveBeenCalled();
    expect(made.saveGitApproval).not.toHaveBeenCalled();
  });

  it("the keychain option is disabled where unsupported", async () => {
    await page({ keychainSupported: false });
    const section = keysSection();

    expect(storageOption(section, "the OS keychain").disabled, "no OS keychain on this platform").toBe(true);
    expect(within(section).getByText("Only available on Windows and macOS.")).toBeTruthy();
    expect(storageOption(section, "keys.toml").checked, "file storage stays the choice").toBe(true);
  });

  it("unreadable keys are listed", async () => {
    await page({ keyStorage: "keychain", unresolvedKeys: ["ollama", "work"] });
    const note = within(keysSection()).getByRole("note");
    // Svelte wraps the sentence across lines; compare the words, not the wrapping.
    const text = (note.textContent ?? "").replace(/\s+/g, " ");

    expect(text).toContain("could not be read: ollama, work");
    expect(text).toContain("Enter them again on the Endpoints page.");
  });
});
