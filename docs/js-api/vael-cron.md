# `vael:cron`

5-field POSIX UTC cron expression parsing, validation, next-run computation, and project schedule inspection.

```ts
import { validate, parse, next, schedules } from "vael:cron";
```

## Exports

### `validate(expr: string): { valid: boolean; error: string | null }`

Validates a 5-field cron expression or macro (`@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly`, `@annually`, `@midnight`) without throwing.

### `parse(expr: string): { raw: string }`

Parses a cron expression or throws a validation diagnostic if invalid.

### `next(expr: string, count?: number, fromUnix?: number): Array<{ unixSeconds: number; utc: string }>`

Computes the next upcoming UTC trigger timestamps starting from `fromUnix` (defaults to current system UTC time; `count` defaults to `5` and is capped at `100`).

### `schedules(): Array<{ name: string; kind: string; cron: string; timezone: string | null; enabled: boolean }>`

Returns all declared task and job schedules from the active project manifest.
