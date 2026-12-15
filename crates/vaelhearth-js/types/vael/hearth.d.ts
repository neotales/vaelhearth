/**
 * Vaelhearth project configuration, environment view, and secret redaction.
 */
declare module "vael:hearth" {
  import type { JobDefinition, TaskDefinition } from "vael:tasks";
  import type { ToolProvider, ToolSpec, ToolTarget } from "vael:tools";

  export type EnvValue =
    | string
    | number
    | boolean
    | {
        value: string;
        secret?: boolean;
      };

  export type DotenvEntry =
    | string
    | {
        path: string;
        required?: boolean;
        os?: string | string[];
        contexts?: string[];
      };

  export type PathEntry =
    | string
    | {
        prepend?: string;
        append?: string;
        os?: string | string[];
        contexts?: string[];
      };

  export interface VaultConfig {
    name: string;
    driver: "age-json" | "age-sqlite" | (string & {});
    path?: string;
    url?: string;
    identity?: string;
    recipient?: string;
    options?: Record<string, string>;
  }

  export interface InventoryHostConfig {
    host: string;
    port?: number;
    username?: string;
    password?: string;
    privateKey?: string;
    private_key?: string;
    passphrase?: string;
    knownHosts?: string;
    known_hosts?: string;
    hostKey?: string;
    host_key?: string;
    agent?: boolean;
    agentSocket?: string;
    agent_socket?: string;
    groups?: string[];
    tags?: string[];
    vars?: Record<string, string>;
  }

  export interface InventoryConfig {
    hosts?: Record<string, InventoryHostConfig>;
    groups?: Record<string, string[]>;
  }

  export interface RemoteModuleConfig {
    name: string;
    url: string;
    commit: string;
    subdir?: string;
  }

  export interface WorkspaceConfig {
    members?: string[];
    exclude?: string[];
  }

  export type PackageScope = "project" | "user" | "global";

  export interface PackageSpec {
    id?: string;
    provider?: ToolProvider | (string & {});
    package?: string;
    path?: string;
    registry?: string;
    version?: string;
    scope?: PackageScope;
    target?: ToolTarget | PackageScope;
    ensure?: "present" | "latest";
    os?: string | string[];
    arch?: string | string[];
    dependsOn?: string[];
    depends_on?: string[];
    reboot?: "never" | "if_required" | "always";
    rebootReason?: string;
    reboot_reason?: string;
    acceptDemands?: string[];
    accept_demands?: string[];
    sideBySide?: boolean;
    side_by_side?: boolean;
    source?: Record<string, unknown>;
  }

  export type PackagesConfig =
    | Array<string | PackageSpec>
    | Record<string, string | PackageSpec>;

  export interface ProjectConfig {
    context?: string;
    env?: Record<string, EnvValue>;
    dotenv?: DotenvEntry[];
    path?: PathEntry[];
    packages?: PackagesConfig;
    tools?: ToolSpec[];
    vaults?: VaultConfig[];
    inventory?: InventoryConfig;
    remotes?: RemoteModuleConfig[];
    workspace?: WorkspaceConfig;
    tasks?: Record<string, TaskDefinition>;
    jobs?: Record<string, JobDefinition>;
  }

  export interface HearthEnv {
    get(key: string): string | undefined;
    set(key: string, value: string): void;
    has(key: string): boolean;
    all(): Record<string, string>;
  }

  /**
   * Registers or merges declarative configuration into the active Vaelhearth manifest.
   */
  export function defineConfig<T extends ProjectConfig>(config: T): T;

  /**
   * @deprecated Use {@link defineConfig} instead.
   */
  export function defineEnv<T extends ProjectConfig>(config: T): T;

  export const env: HearthEnv;
  export function context(): string;
  export function projectRoot(): string;
  export function registerSecret(value: string): void;
}
