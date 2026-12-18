// Helper module in the mixed graph: loads the portable shim transitively.
import { defineConfig } from "vael:env";

export const portableConfig = defineConfig({
  env: { MIXED_HELPER: "sentinel-helper-portable-value" },
});
