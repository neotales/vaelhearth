import { defineConfig } from "vael:hearth";
import { job, task } from "vael:tasks";
import { list as listOspm } from "vael:ospm";
import { ok } from "vael:results";
import { retrySync, Delay } from "vael:resilience";
import { equalFold } from "vael:strings";
import { buildCheckSummary } from "./tasks/helpers.ts";

// Opt-in shared modules (disabled by default; enable via `--allow-github` /
// `--allow-npm`, `VAELHEARTH_ALLOW_GITHUB=1` / `VAELHEARTH_ALLOW_NPM=1`, or
// `vh config set --global js.allow_github true` / `js.allow_npm true`):
//
// import { helper } from "gh:acme/shared-tasks@v1.0.0/mod.ts";
// import { z } from "npm:zod@^3.24.0";

task("check", {
  desc: "Verify environment, OSPM inventory, and TypeScript helper",
  run(ctx) {
    const res = buildCheckSummary(ctx);
    if (!res.ok) {
      return res;
    }
    const managers = retrySync(
      () => ok(listOspm().filter((m) => m.available).map((m) => m.name)),
      { maxAttempts: 2, delay: Delay.fixed(0) },
    );
    const availableOspm = managers.ok ? managers.value.join(",") : "";
    const isDev = equalFold(res.value.environment, "DEVELOPMENT");
    return ok({
      mode: isDev ? "dev" : res.value.environment,
      context: res.value.context,
      ospmCount: availableOspm ? String(availableOspm.split(",").length) : "0",
    });
  },
});

job("verify", {
  desc: "Multi-step verification pipeline",
  steps: [
    "check",
    {
      id: "summary",
      run(ctx) {
        if (ctx.outputs.check?.mode !== "dev") {
          throw new Error(`unexpected check mode: ${ctx.outputs.check?.mode}`);
        }
        return {
          status: `verified-${ctx.outputs.check.mode}`,
        };
      },
    },
  ],
});

export default defineConfig({
  env: {
    APP_ENV: "development",
  },
  tools: [
    {
      id: "git",
      provider: "default",
    },
  ],
});
