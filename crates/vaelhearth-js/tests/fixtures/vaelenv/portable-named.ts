// Synthetic portable named-only fixture: shim loaded, no legacy
// registration, no default export. Nothing is ingested.
import { defineConfig } from "vael:env";

export const config = defineConfig({
  env: { NAMED_ONLY: "must-not-ingest" },
});
