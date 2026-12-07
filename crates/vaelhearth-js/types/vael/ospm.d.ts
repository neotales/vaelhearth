/**
 * Direct access to registered system and ecosystem package managers.
 */
declare module "vael:ospm" {
  export type OspmManagerName =
    | "apt"
    | "pacman"
    | "dnf"
    | "yum"
    | "apk"
    | "zypper"
    | "flatpak"
    | "aur"
    | "brew"
    | "macports"
    | "freebsd-ports"
    | "choco"
    | "winget"
    | "scoop"
    | "cargo"
    | "go"
    | "pnpm"
    | "bun"
    | "npm"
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
    | "rv";

  export interface OspmManagerInfo {
    name: string;
    kind: string;
    executable: string | null;
    available: boolean;
    capabilities: string[];
  }

  export interface OspmPackageInfo {
    name: string;
    version: string;
    metadata: Record<string, string>;
  }

  export interface OspmOpOptions {
    version?: string;
    cask?: boolean;
    global?: boolean;
    extraArgs?: string[];
    extra_args?: string[];
  }

  export interface OspmOpResult {
    ok: boolean;
    manager: string;
    operation: string;
    packages: string[];
    message?: string;
  }

  export interface PackageManagerHandle extends OspmManagerInfo {
    install(pkg: string | string[], opts?: OspmOpOptions): Promise<OspmOpResult>;
    remove(pkg: string | string[], opts?: OspmOpOptions): Promise<OspmOpResult>;
    uninstall(pkg: string | string[], opts?: OspmOpOptions): Promise<OspmOpResult>;
    update(pkg?: string | string[], opts?: OspmOpOptions): Promise<OspmOpResult>;
    upgrade(pkg?: string | string[], opts?: OspmOpOptions): Promise<OspmOpResult>;
    isInstalled(pkg: string, opts?: OspmOpOptions): Promise<boolean>;
    list(query?: string, opts?: OspmOpOptions): Promise<OspmPackageInfo[]>;
    search(query: string, opts?: OspmOpOptions): Promise<OspmPackageInfo[]>;
    updateSources(opts?: OspmOpOptions): Promise<OspmOpResult>;
    pin(pkg: string, opts?: OspmOpOptions): Promise<OspmOpResult>;
    unpin(pkg: string, opts?: OspmOpOptions): Promise<OspmOpResult>;
  }

  export function find(
    name: OspmManagerName | (string & {}) | (OspmManagerName | (string & {}))[],
  ): PackageManagerHandle | undefined;
  export function get(name: OspmManagerName | (string & {})): PackageManagerHandle;
  export function list(): OspmManagerInfo[];
  export function available(): OspmManagerInfo[];
  export function has(name: OspmManagerName | (string & {})): boolean;
}
