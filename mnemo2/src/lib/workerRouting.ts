import type { WorkerRouting } from "./types";

/**
 * The mission-control routing chip (plan 2ba2168a, design §4.10): what the
 * dispatch-time decision did for one worker — the routing hint's vote when it
 * cleared, else the tier the lead chose. Pure — the card renders, the tests
 * pin the wording.
 */

/**
 * The routing chip's text, or `null` when the dispatch recorded no decision:
 * - a cleared routing hint reads `Hint: high 0.86` (tier and share);
 * - a fallback reads `fallback routine`;
 * - otherwise `lead chose high` (the lead's tier, else the tier that ran);
 * - no tier at all: no chip.
 */
export function routingChipText(routing: WorkerRouting | null | undefined): string | null {
  if (!routing) return null;
  if (routing.cleared && routing.hint_tier !== null) {
    const share = routing.confidence === null ? "" : ` ${routing.confidence.toFixed(2)}`;
    return `Hint: ${routing.hint_tier}${share}`;
  }
  const chosen = routing.lead_tier ?? routing.ran_tier;
  if (chosen === null) return null;
  return routing.routed_by === "fallback" ? `fallback ${chosen}` : `lead chose ${chosen}`;
}
