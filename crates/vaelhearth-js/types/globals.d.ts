/**
 * Ambient runtime globals for Vaelhearth (`vh` / `vhearth`), backed by
 * VaelJS Lite (`QuickJS-NG`) with Vaelhearth automation host modules.
 *
 * `node:*` compatibility modules are intentionally omitted.
 */

interface VaelConsole {
  log(...args: unknown[]): void;
  debug(...args: unknown[]): void;
  info(...args: unknown[]): void;
  warn(...args: unknown[]): void;
  error(...args: unknown[]): void;
}

interface VaelBuiltInModuleMap {
  "vael:ansi": typeof import("vael:ansi");
  "vael:assert": typeof import("vael:assert")["default"];
  "vael:chars": typeof import("vael:chars");
  "vael:concurrency": typeof import("vael:concurrency");
  "vael:console": typeof import("vael:console")["default"];
  "vael:cron": typeof import("vael:cron");
  "vael:error": typeof import("vael:error");
  "vael:exec": typeof import("vael:exec");
  "vael:fmt": typeof import("vael:fmt");
  "vael:fmt/bytes": typeof import("vael:fmt/bytes");
  "vael:fmt/duration": typeof import("vael:fmt/duration");
  "vael:fmt/inspect": typeof import("vael:fmt/inspect");
  "vael:fmt/printf": typeof import("vael:fmt/printf");
  "vael:fmt/strip-ansi-code": typeof import("vael:fmt/strip-ansi-code");
  "vael:fs": typeof import("vael:fs");
  "vael:hearth": typeof import("vael:hearth");
  "vael:inventory": typeof import("vael:inventory");
  "vael:os": typeof import("vael:os");
  "vael:os/dirs": typeof import("vael:os/dirs");
  "vael:ospm": typeof import("vael:ospm");
  "vael:path": typeof import("vael:path");
  "vael:resilience": typeof import("vael:resilience");
  "vael:resilience/http": typeof import("vael:resilience/http");
  "vael:results": typeof import("vael:results");
  "vael:slices": typeof import("vael:slices");
  "vael:ssh": typeof import("vael:ssh");
  "vael:strings": typeof import("vael:strings");
  "vael:tasks": typeof import("vael:tasks");
  "vael:template": typeof import("vael:template");
  "vael:tools": typeof import("vael:tools");
  "vael:uuid": typeof import("vael:uuid");
  "vael:uuid/v4": typeof import("vael:uuid/v4");
  "vael:uuid/v7": typeof import("vael:uuid/v7");
  "vael:vaults": typeof import("vael:vaults");
}

interface VaelGlobal {
  readonly engine: "vael-lite";
  getBuiltInModulesList(): Array<keyof VaelBuiltInModuleMap>;
  getBuiltInModule<K extends keyof VaelBuiltInModuleMap>(
    specifier: K,
  ): VaelBuiltInModuleMap[K];
  getBuiltInModule(specifier: string): unknown;
}

declare const Vael: VaelGlobal;
declare const console: VaelConsole;
