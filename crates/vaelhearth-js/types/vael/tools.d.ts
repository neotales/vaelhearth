/**
 * Declarative and imperative tool provisioning via Aqua, GitHub Releases, Cargo, Go, and OSPM.
 */
declare module "vael:tools" {
  import type * as ospmMod from "vael:ospm";

  export type ToolProvider =
    | "default"
    | "vpkg"
    | "aqua"
    | "github"
    | "gitlab"
    | "archive"
    | "cargo"
    | "go"
    | "npm"
    | "pnpm"
    | "bun"
    | "deno"
    | "uv"
    | "pipx"
    | "dotnet"
    | "gem"
    | "composer"
    | "cabal"
    | "jbang"
    | "luarocks"
    | "mint"
    | "mix"
    | "rv"
    | "apt"
    | "pacman"
    | "brew"
    | "macports"
    | "freebsd-ports"
    | "flatpak"
    | "aur"
    | "choco"
    | "winget"
    | "scoop"
    | "win-installer"
    | "dnf"
    | "yum"
    | "apk"
    | "zypper";

  export type ToolTarget = "project" | "user" | "host";

  export interface ToolDeclaration {
    id: string;
    version?: string;
    provider?: ToolProvider;
    target?: ToolTarget;
    /** @deprecated Use `target` instead. */
    scope?: "project" | "global";
    os?: string | string[];
    repo?: string;
    apiBase?: string;
    assetPattern?: string;
    targetTemplates?: Record<string, string>;
    osMapping?: Record<string, string>;
    archMapping?: Record<string, string>;
    include?: string[];
    exclude?: string[];
    libc?: "gnu" | "musl" | "auto";
    versionPrefix?: string;
    prerelease?: boolean;
    format?: "tar.gz" | "tar.xz" | "tar.bz2" | "tar" | "zip" | "raw";
    stripComponents?: number;
    binPath?: string;
    registryPath?: string;
    registryRef?: string;
    url?: string;
    sha256?: string;
    checksumAsset?: string;
    binaries?: string[];
    locked?: boolean;
  }

  export type ToolSpec = string | ToolDeclaration;

  export interface ToolStatusInfo {
    id: string;
    version: string | null;
    installed: boolean;
    skipped: boolean;
    reason?: string | null;
    provider?: string | null;
    target?: ToolTarget | null;
    binDir: string | null;
    binaries: string[];
  }

  export function requireTool(spec: ToolSpec): void;
  export function listTools(): ToolStatusInfo[];
  export function whichTool(binary: string): string | undefined;
  export function toolPath(id: string): string | undefined;
  export function installTool(
    spec: ToolSpec,
    options?: { locked?: boolean },
  ): ToolStatusInfo;
  export function ensureTool(spec: ToolSpec): ToolStatusInfo;
  export const ospm: typeof ospmMod;
}
