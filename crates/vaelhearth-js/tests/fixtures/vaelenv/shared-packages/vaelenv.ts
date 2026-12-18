// Shared cross-host fixture (TS form): identical `packages` declaration to
// the sibling vaelenv.yaml / vaelenv.toml in this directory. Portable-only
// (`vael:env`, no legacy registration). See README.md in this directory for
// the ordered requests and cross-host QA instructions.
import { defineConfig, definePackages } from "vael:env";

export default defineConfig({
  packages: definePackages([
    "neotales/ripgrep@14.1.0",
    "brew:jq",
    "./tools/custom.vpkg",
    { id: "neotales/fd", version: "10.0.0", os: ["linux", "macos"] },
  ]),
});
