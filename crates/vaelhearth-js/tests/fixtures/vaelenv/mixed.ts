// Synthetic genuinely-mixed fixture: portable shim loaded, legacy
// registration invoked, and a default exported. Must be rejected.
import { defineConfig as legacyDefineConfig } from "vael:hearth";
import { defineConfig as portableDefineConfig } from "vael:env";

legacyDefineConfig({
  env: { MIXED_LEGACY: "sentinel-legacy-value" },
});

export default portableDefineConfig({
  env: { MIXED_PORTABLE: "sentinel-portable-value" },
});
