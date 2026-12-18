// Negative strict type-check fixture for the pinned TS gate
// (eng/check-vael-env-types.vts): schema v1 rules encoded in the emitted
// `vael:env` types must be compile errors. The gate copies this file into
// the scratch project and asserts tsc FAILS with TS2322
// (`Type '2' is not assignable to type '1'` for schemaVersion).
import { defineConfig } from "vael:env";

export const bad = defineConfig({ schemaVersion: 2 });
