/**
 * 5-field POSIX UTC cron expression parsing and project schedule inspection.
 */
declare module "vael:cron" {
  export interface CronValidationResult {
    valid: boolean;
    error: string | null;
  }

  export interface CronNextRun {
    unixSeconds: number;
    utc: string;
  }

  export interface ProjectScheduleInfo {
    name: string;
    kind: string;
    cron: string;
    timezone: string | null;
    enabled: boolean;
  }

  export function validate(expr: string): CronValidationResult;
  export function parse(expr: string): { raw: string };
  export function next(
    expr: string,
    count?: number,
    fromUnix?: number,
  ): CronNextRun[];
  export function schedules(): ProjectScheduleInfo[];
}
