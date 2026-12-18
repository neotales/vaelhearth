// Synthetic portable-only fixture: inert `vael:env` identity helpers plus
// a default export. No legacy registration, no real secrets or user config.
import { defineConfig, definePackages } from "vael:env";

export default defineConfig({
  env: { PORTABLE_ONLY: "portable-yes" },
  packages: definePackages(["neotales/ripgrep@14.1.0"]),
  tasks: {
    portable_check: {
      description: "Synthetic portable task declaration",
      run() {
        return { portable_task: "ran" };
      },
    },
  },
});
