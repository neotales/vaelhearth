// Synthetic legacy-only fixture: `vael:hearth` registration plus a plain
// default export that legacy behaviour ignores. No `vael:env` in the graph.
import { defineConfig } from "vael:hearth";

defineConfig({
  env: { LEGACY_ONLY: "legacy-registered" },
});

export default {
  env: { IGNORED_DEFAULT: "must-not-ingest" },
  packages: ["neotales/ripgrep@14.1.0"],
};
