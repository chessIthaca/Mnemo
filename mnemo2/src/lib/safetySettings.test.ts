import { describe, expect, it, vi } from "vitest";
import {
  SAFETY_MODES,
  SAFETY_RULE_KINDS,
  createSafetyTransport,
  createTauriSafetyTransport,
  emptyRule,
  formatGitApproval,
  normalizeSafetySettings,
  parseGitApproval,
  ruleDraft,
  rulesDiffer,
  safetyModeMeta,
  setPreviewSafetyTransport,
  type SafetyRule,
  type SafetyTransport,
} from "./safetySettings";

/** A wire snapshot with one literal rule whose `kind` was omitted (serde skips the default). */
const WIRE = {
  mode: "auto-approve-project",
  rules: [
    { tool: "file_write", pattern: "^file_write:.*" },
    { tool: "shell", pattern: "cargo test", kind: "command_class" as const },
  ],
  project_open: true,
  live_lead: true,
  git_approval: ["merge", "push"],
  key_storage: "file" as const,
  keychain_supported: true,
  unresolved_keys: [] as string[],
};

/** The four words the backend's `parse_safety_mode` accepts. */
const MODE_WORDS = ["approve-each-action", "auto-read-approve-writes", "auto-approve-project", "autonomous"];

describe("safety mode metadata", () => {
  it("lists exactly the four [general] safety modes, least to most permissive", () => {
    expect(SAFETY_MODES.map((mode) => mode.id)).toEqual(MODE_WORDS);
    expect(new Set(SAFETY_MODES.map((mode) => mode.id)).size).toBe(4);
  });

  it("gives every mode a label and a one-line explanation", () => {
    for (const mode of SAFETY_MODES) {
      expect(mode.label.trim(), mode.id).not.toBe("");
      expect(mode.explanation.trim(), mode.id).not.toBe("");
      expect(mode.explanation.split("\n"), mode.id).toHaveLength(1);
    }
  });

  it("marks the no-prompt mode risky and every asking mode safe", () => {
    expect(SAFETY_MODES.filter((mode) => mode.risky).map((mode) => mode.id)).toEqual(["autonomous"]);
    expect(safetyModeMeta("autonomous").risky).toBe(true);
    expect(safetyModeMeta("approve-each-action").risky).toBe(false);
  });

  it("falls back to the default mode's metadata for an unknown word", () => {
    // The wire is ours, but a config written by a newer build must not crash the page.
    expect(safetyModeMeta("no-such-mode" as never).id).toBe("approve-each-action");
  });
});

describe("safety settings normalization", () => {
  it("defaults an omitted rule kind to literal and keeps file order", () => {
    expect(normalizeSafetySettings(WIRE)).toEqual({
      mode: "auto-approve-project",
      rules: [
        { tool: "file_write", pattern: "^file_write:.*", kind: "literal" },
        { tool: "shell", pattern: "cargo test", kind: "command_class" },
      ],
      project_open: true,
      live_lead: true,
      git_approval: ["merge", "push"],
      keyStorage: "file",
      keychainSupported: true,
      unresolvedKeys: [],
    });
  });


  it("maps the wire's key-storage fields onto the page's names", () => {
    const keychainWire = { ...WIRE, key_storage: "keychain" as const, unresolved_keys: ["work"] };
    expect(normalizeSafetySettings(keychainWire)).toMatchObject({
      keyStorage: "keychain",
      keychainSupported: true,
      unresolvedKeys: ["work"],
    });
  });


  it("reads a wire without the key-storage fields as plain file storage", () => {
    // The backend always sends them; an older host's reply simply lacks them,
    // and the page must not offer a switch it cannot make.
    const olderWire = JSON.parse(
      JSON.stringify({ ...WIRE, key_storage: undefined, keychain_supported: undefined, unresolved_keys: undefined }),
    );
    expect(normalizeSafetySettings(olderWire)).toMatchObject({
      keyStorage: "file",
      keychainSupported: false,
      unresolvedKeys: [],
    });
  });


  it("reads a wire without a git list as an empty one", () => {
    // The backend always sends the field; an older host's reply simply lacks it.
    const olderWire = JSON.parse(JSON.stringify({ ...WIRE, git_approval: undefined }));
    expect(normalizeSafetySettings(olderWire).git_approval).toEqual([]);
  });


  it("names both rule kinds with a blurb", () => {
    expect(SAFETY_RULE_KINDS.map((kind) => kind.value)).toEqual(["literal", "command_class"]);
    for (const kind of SAFETY_RULE_KINDS) expect(kind.blurb.trim()).not.toBe("");
  });
});

describe("rule drafts", () => {
  it("starts a blank row on the literal kind", () => {
    expect(emptyRule()).toEqual({ tool: "", pattern: "", kind: "literal" });
  });

  it("trims the tool but keeps the pattern byte-for-byte", () => {
    const parsed = ruleDraft({ tool: "  file_write ", pattern: "^file_write: .*$", kind: "literal" });
    expect(parsed).toEqual({
      rule: { tool: "file_write", pattern: "^file_write: .*$", kind: "literal" },
    });
  });

  it("rejects a blank tool or pattern with a plain message", () => {
    expect(ruleDraft({ tool: "  ", pattern: ".*", kind: "literal" })).toEqual({
      error: "Enter the tool the rule applies to.",
    });
    expect(ruleDraft({ tool: "shell", pattern: " ", kind: "command_class" })).toEqual({
      error: "Enter the pattern the rule matches.",
    });
  });

  it("compares rule lists for the editor's dirty check", () => {
    const a: SafetyRule[] = [{ tool: "shell", pattern: "cargo test", kind: "command_class" }];
    expect(rulesDiffer(a, [{ tool: "shell", pattern: "cargo test", kind: "command_class" }])).toBe(false);
    expect(rulesDiffer(a, [{ tool: "shell", pattern: "cargo build", kind: "command_class" }])).toBe(true);
    expect(rulesDiffer(a, [])).toBe(true);
  });
});

describe("git approval list", () => {
  it("splits on commas, spaces and new lines, folding case and duplicates", () => {
    expect(parseGitApproval("merge, push")).toEqual({ operations: ["merge", "push"] });
    expect(parseGitApproval("Merge,PUSH\nrebase merge")).toEqual({ operations: ["merge", "push", "rebase"] });
  });

  it("treats blank text as an empty list", () => {
    expect(parseGitApproval("")).toEqual({ operations: [] });
    expect(parseGitApproval(" , ")).toEqual({ operations: [] });
  });

  it("names a malformed entry instead of saving it", () => {
    expect(parseGitApproval("push --force")).toEqual({
      error: '"--force" is not a git subcommand — use one word, like merge or push.',
    });
    expect(parseGitApproval("pu$h")).toEqual({
      error: '"pu$h" is not a git subcommand — use one word, like merge or push.',
    });
  });

  it("formats a saved list as the field text", () => {
    expect(formatGitApproval(["merge", "push"])).toBe("merge, push");
    expect(formatGitApproval([])).toBe("");
  });
});

describe("safety transport", () => {
  it("maps every method to its command and normalizes the reply", async () => {
    const invoked: { command: string; args?: Record<string, unknown> }[] = [];
    const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
      invoked.push({ command, args });
      return WIRE;
    });
    const transport = createTauriSafetyTransport({
      invoke: invoke as unknown as typeof import("@tauri-apps/api/core").invoke,
    });
    const rules: SafetyRule[] = [{ tool: "file_write", pattern: "^file_write:.*", kind: "literal" }];

    await expect(transport.get()).resolves.toEqual(normalizeSafetySettings(WIRE));
    await expect(transport.saveMode("autonomous")).resolves.toEqual(normalizeSafetySettings(WIRE));
    await expect(transport.saveRules(rules)).resolves.toEqual(normalizeSafetySettings(WIRE));
    await expect(transport.saveGitApproval(["merge"])).resolves.toEqual(normalizeSafetySettings(WIRE));
    await expect(transport.saveKeyStorage("keychain")).resolves.toEqual(normalizeSafetySettings(WIRE));

    expect(invoked).toEqual([
      { command: "safety_settings_get", args: undefined },
      { command: "save_safety_mode", args: { mode: "autonomous" } },
      { command: "save_safety_rules", args: { rules } },
      { command: "save_git_approval", args: { operations: ["merge"] } },
      { command: "save_key_storage", args: { storage: "keychain" } },
    ]);
  });

  it("prefers the preview transport and falls back to null in a plain browser", async () => {
    const planted: SafetyTransport = {
      get: async () => normalizeSafetySettings(WIRE),
      saveMode: async () => normalizeSafetySettings(WIRE),
      saveRules: async () => normalizeSafetySettings(WIRE),
      saveGitApproval: async () => normalizeSafetySettings(WIRE),
      saveKeyStorage: async () => normalizeSafetySettings(WIRE),
    };
    expect(createSafetyTransport()).toBeNull();
    setPreviewSafetyTransport(planted);
    expect(createSafetyTransport()).toBe(planted);
    await expect(createSafetyTransport()?.get()).resolves.toMatchObject({ mode: "auto-approve-project" });
    setPreviewSafetyTransport(null);
    expect(createSafetyTransport()).toBeNull();
  });
});
