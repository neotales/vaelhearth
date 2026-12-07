# `vael:ospm`

Provided by the reusable [`vael-mod-ospm`](../../crates/vael-mod-ospm/README.md) crate backed by [`vaelhearth-tools::OspmRegistry`](../../crates/vaelhearth-tools/README.md) (`submodules/rs-ospm` + shell-free package manager CLI adapters). Gives scripts direct access to system and ecosystem package managers for machine provisioning and desired-state setup (`state: true`). See also [`docs/tools.md`](../tools.md).

Also available on `vael:tools` as `ospm` (`import { ospm } from "vael:tools"`).

```ts
import { find, get, list, available, has } from "vael:ospm";
// or:
import { ospm } from "vael:tools";

const choco = ospm.find("choco");
if (choco) {
  await choco.install("terraform@latest");
}
```

## Supported Managers Today

- **Wired (consolidated `rs-ospm` crates + shell-free CLI):**
  - OS (`kind: "os"`): `apt` (`apt-get`), `pacman`, `dnf` (`dnf5`), `yum`, `flatpak`, `aur` (`pacman` query/uninstall + AUR RPC search) via `neotales-ospm-linux`; `brew` (`homebrew`), `macports` (`port`), `freebsd-ports` (`ports`) via `neotales-ospm-unix`; `choco` (`chocolatey`), `winget`, `scoop` via `neotales-ospm-windows`; `apk` and `zypper` via shell-free CLI.
  - Language (`kind: "lang"`): `cargo`, `go` (`golang`), `pnpm`, `bun`, `uv`, `dotnet` (`dotnet-tool`), `gem` (`rubygems`), `composer`, `cabal`, `jbang`, `luarocks`, `mint`, `mix` (`mix-escript`), `rv` via `neotales-ospm-lang-tools`; `npm`, `deno`, `pipx` via shell-free CLI.
- **Archive & Release providers (`tools:` `provider:`):** `aqua`, `github`, `gitlab`, and `archive` (via `neotales-ospm-archives`). See the full per-operation matrix in [`docs/tools.md`](../tools.md#4-imperative-package-manager-registry-vaelospm--vaeltoolsospm).

## Types

```ts
interface OspmManagerInfo {
  name: string;
  kind: string; // e.g. "os" | "language"
  executable: string | null;
  available: boolean;
  capabilities: string[];
}

interface OspmPackageInfo {
  name: string;
  version: string;
  metadata: Record<string, string>;
}

interface OspmOpOptions {
  version?: string;
  cask?: boolean;
  global?: boolean;
  extraArgs?: string[];
  extra_args?: string[];
}

interface OspmOpResult {
  ok: boolean;
  manager: string;
  operation: string;
  packages: string[];
  message?: string;
}

interface PackageManagerHandle extends OspmManagerInfo {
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
```

## Registry Exports

### `find(name: string): PackageManagerHandle | undefined`

Looks up manager `name` (aliases such as `apt-get`, `chocolatey`, `homebrew`, `golang` are normalized) and probes whether its executable is currently available on `PATH`. Returns an async `PackageManagerHandle` if found **and** available, or `undefined` otherwise.

### `get(name: string): PackageManagerHandle`

Returns a `PackageManagerHandle` for a registered manager (throws `VH404` if `name` is unknown; throws `VH501` if OSPM bridge is unconfigured or manager executable is unavailable when invoked).

### `has(name: string): boolean`

Returns `true` if `name` is both registered and available on `PATH`.

### `list(): OspmManagerInfo[]`

Returns status entries for all registered package managers in the registry.

### `available(): OspmManagerInfo[]`

Returns only registered package managers currently available on `PATH`.

## Capability Gating & `name@version` Shorthand

- Mutating operations (`install`, `remove`/`uninstall`, `update`/`upgrade`, `updateSources`, `pin`, `unpin`) require `Capability::ToolInstall` (`VH501` under `--strict-trust` without an approved trust policy grant).
- Query operations (`isInstalled`, `list`, `search`) work without `ToolInstall`.
- Package specs of the form `"pkg@version"` (e.g. `"terraform@latest"`, `"ripgrep@14.1.0"`, or scoped `@org/pkg@1.2.3`) are parsed automatically into `(name, version)` when `opts.version` is omitted; `"latest"` resolves cleanly to unpinned latest installation where supported.
