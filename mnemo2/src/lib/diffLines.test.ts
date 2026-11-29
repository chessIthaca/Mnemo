import { describe, expect, it } from "vitest";
import {
  computeDiff,
  LCS_CELL_BUDGET,
  LCS_FALLBACK_MAX_LINES,
  parseUnifiedDiff,
} from "./diffLines";

/** Two 1500-line texts whose first `shared` lines are identical. */
function largePair(shared: number): { oldLines: string[]; newLines: string[] } {
  const prefix = Array.from({ length: shared }, (_, index) => `shared ${index}`);
  const remainder = (label: string) =>
    Array.from({ length: 1500 - shared }, (_, index) => `${label} ${index}`);
  return { oldLines: [...prefix, ...remainder("old")], newLines: [...prefix, ...remainder("new")] };
}

describe("computeDiff past the LCS cell budget", () => {
  it("falls back to a capped remove/add dump instead of running the LCS", () => {
    const { oldLines, newLines } = largePair(100);
    expect(oldLines.length * newLines.length).toBeGreaterThan(LCS_CELL_BUDGET);

    const diff = computeDiff(oldLines.join("\n"), newLines.join("\n"));

    // The 100 identical opening lines would be context lines if the LCS had run.
    expect(diff.filter((line) => line.type === "context")).toEqual([]);
    expect(diff[0]).toEqual({
      type: "meta",
      text: "@@ diff truncated: 1500×1500 lines exceeds client budget — showing capped remove/add @@",
    });
    // Both sides fit the render cap, so the dump keeps every line.
    expect(diff.filter((line) => line.type === "remove")).toHaveLength(oldLines.length);
    expect(diff.filter((line) => line.type === "add")).toHaveLength(newLines.length);
    expect(diff.some((line) => line.text.includes("more removed lines omitted"))).toBe(false);
  });

  it("caps a huge dump and tells how many lines each side omitted", () => {
    const oldLines = Array.from({ length: 5000 }, (_, index) => `old ${index}`);
    const newLines = Array.from({ length: 5000 }, (_, index) => `new ${index}`);

    const diff = computeDiff(oldLines.join("\n"), newLines.join("\n"));

    const cap = Math.floor(LCS_FALLBACK_MAX_LINES / 2);
    const omitted = 5000 - cap;
    expect(diff.filter((line) => line.type === "remove")).toHaveLength(cap);
    expect(diff.filter((line) => line.type === "add")).toHaveLength(cap);
    expect(diff.map((line) => line.text)).toContain(
      `@@ … ${omitted} more removed lines omitted … @@`,
    );
    expect(diff.map((line) => line.text)).toContain(
      `@@ … ${omitted} more added lines omitted … @@`,
    );
    // The painted node count stays bounded: header + both capped sides + the two counts.
    expect(diff).toHaveLength(cap * 2 + 3);
  });
});

describe("parseUnifiedDiff edges", () => {
  it("keeps a no-newline marker and never drops the last line", () => {
    const diff = [
      "--- a/file.txt",
      "+++ b/file.txt",
      "@@ -1 +1 @@",
      "-old",
      "+new",
      "\\ No newline at end of file",
    ].join("\n");

    expect(parseUnifiedDiff(diff)).toEqual([
      { type: "meta", text: "--- a/file.txt" },
      { type: "meta", text: "+++ b/file.txt" },
      { type: "meta", text: "@@ -1 +1 @@" },
      { type: "remove", text: "old" },
      { type: "add", text: "new" },
      { type: "context", text: "\\ No newline at end of file" },
    ]);
  });

  it("does not turn a binary diff header into an added or removed line", () => {
    const diff = parseUnifiedDiff(
      "--- a/logo.png\n+++ b/logo.png\nBinary files a/logo.png and b/logo.png differ\n",
    );

    expect(diff.map((line) => line.type)).toEqual(["meta", "meta", "context"]);
    expect(diff[2]).toEqual({
      type: "context",
      text: "Binary files a/logo.png and b/logo.png differ",
    });
  });
});
