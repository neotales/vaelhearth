// Positive strict type-check fixture for the pinned TS gate
// (eng/check-vael-env-types.vts): named AND default `vael:env` imports
// against the actual emitted declarations, plus the distinct legacy
// `vael:hearth` registering API. The gate copies this file to
// `.vaelenv.ts` in a scratch project whose types/ directory was emitted
// by `vh types init`, then runs strict `tsc`. It is not loaded by cargo.
import portableDefault, {
  defineConfig,
  definePackages,
  defineTask,
  type VaelEnvConfig,
} from "vael:env";
import { defineConfig as legacyDefineConfig } from "vael:hearth";

const packages = definePackages(["neotales/ripgrep@14.1.0"]);
const config: VaelEnvConfig = defineConfig({
  env: { APP_ENV: "development" },
  packages,
});

// Default-export helpers are the same identity functions as the named ones.
const viaDefault: VaelEnvConfig = portableDefault.defineConfig(config);

const task = defineTask({
  run() {
    return { ok: "true" };
  },
});

// Legacy `vael:hearth` registration is a distinct, registering API.
legacyDefineConfig({ env: { LEGACY_ONLY: "1" } });

export { task, viaDefault };
export default config;
