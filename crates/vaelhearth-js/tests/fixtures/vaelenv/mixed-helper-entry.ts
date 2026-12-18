// Synthetic mixed-via-helper fixture: the entry never names `vael:env`,
// but a helper module does, and legacy registration plus a default follow.
import { defineConfig } from "vael:hearth";
import { portableConfig } from "./mixed-helper.ts";

defineConfig({
  env: { MIXED_HELPER_LEGACY: "sentinel-helper-legacy-value" },
});

export default portableConfig;
