import { ok, fail, type Result } from "vael:results";
import { VaelError } from "vael:error";
import type { TaskContext } from "vael:tasks";

export interface CheckSummary {
  projectRoot: string;
  context: string;
  environment: string;
}

export function buildCheckSummary(
  ctx: TaskContext,
): Result<CheckSummary, VaelError> {
  const appEnv = ctx.env.get("APP_ENV") ?? "";
  if (!appEnv) {
    return fail(new VaelError("APP_ENV must be set", { code: "E_MISSING_ENV" }));
  }
  return ok({
    projectRoot: ctx.projectRoot,
    context: ctx.context,
    environment: appEnv,
  });
}
