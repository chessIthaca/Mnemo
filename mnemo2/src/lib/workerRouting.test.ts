import { describe, expect, it } from "vitest";
import type { WorkerRouting } from "./types";
import { routingChipText } from "./workerRouting";

/**
 * The mission-control routing chip (plan 2ba2168a, design §4.10): the wording
 * the worker card shows for a dispatch decision.
 */

/** One decision, with per-test overrides. */
function routing(overrides: Partial<WorkerRouting> = {}): WorkerRouting {
  return {
    hint_tier: "routine",
    confidence: 0.62,
    cleared: true,
    lead_tier: null,
    routed_by: "knn",
    ran_tier: "routine",
    nudged: null,
    ...overrides,
  };
}

describe("routingChipText", () => {
  it("reads the cleared hint with its share", () => {
    expect(routingChipText(routing())).toBe("Hint: routine 0.62");
  });

  it("drops the share when none was recorded", () => {
    expect(routingChipText(routing({ confidence: null }))).toBe("Hint: routine");
  });

  it("names the lead's tier when the hint did not clear", () => {
    expect(
      routingChipText(
        routing({ cleared: false, hint_tier: "high", lead_tier: "high", routed_by: "lead" }),
      ),
    ).toBe("lead chose high");
  });

  it("names a fallback", () => {
    expect(
      routingChipText(
        routing({ cleared: false, hint_tier: null, lead_tier: "routine", routed_by: "fallback" }),
      ),
    ).toBe("fallback routine");
  });

  it("falls back to the tier that ran, then to no chip", () => {
    expect(
      routingChipText(
        routing({ cleared: false, hint_tier: null, lead_tier: null, ran_tier: "trivial" }),
      ),
    ).toBe("lead chose trivial");
    expect(
      routingChipText(
        routing({ cleared: false, hint_tier: null, lead_tier: null, ran_tier: null }),
      ),
    ).toBeNull();
  });

  it("renders nothing without a decision", () => {
    expect(routingChipText(null)).toBeNull();
    expect(routingChipText(undefined)).toBeNull();
  });
});
