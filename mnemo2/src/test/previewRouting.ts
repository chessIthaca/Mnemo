/**
 * Dev-only seed for the `settings-tiers` preview scene: an in-memory routing
 * transport, so the Tiers page's Routing hint block loads and its Show/Hide
 * cards visibly save in a plain browser (no Tauri host).
 */
import {
  setPreviewRoutingTransport,
  type RoutingModeName,
  type RoutingStatusWire,
  type RoutingTransport,
  type TiersTopControl,
} from "../lib/routingSettings";

/** The control the scene opens on: the hint shown, 42 finished steps learned. */
const CONTROL: TiersTopControl = { choice: "suggest", knn_rows: 42, knn_min_rows: 30 };

/** An in-memory transport: the saved mode lives in this closure. */
export function createPreviewRoutingTransport(): RoutingTransport {
  let control = structuredClone(CONTROL);
  const routing = (): RoutingStatusWire => ({
    settings: { mode: control.choice, knn_min_share: 0.8, knn_min_rows: 30, fallback_tier: "high" },
  });
  return {
    topControl: async () => structuredClone(control),
    saveTopControl: async (choice: RoutingModeName) => {
      control = { ...control, choice };
      return structuredClone(control);
    },
    routingStatus: async () => routing(),
  };
}

/** Wire the preview transport for the `settings-tiers` scene; returns the restore. */
export function seedPreviewRouting(): () => void {
  setPreviewRoutingTransport(createPreviewRoutingTransport());
  return () => setPreviewRoutingTransport(null);
}
