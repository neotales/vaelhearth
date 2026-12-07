/**
 * Inventory lookup and trust-enforced SSH client bridge.
 */
declare module "vael:inventory" {
  import type { SshConnection } from "vael:ssh";

  export interface InventoryHostSummary {
    name: string;
    host: string;
    port: number;
    username: string;
    groups: string[];
    tags: string[];
    vars: Record<string, string>;
  }

  export interface InventoryConnectOverrides {
    port?: number;
    username?: string;
    knownHosts?: string;
    password?: string;
    privateKey?: string;
    passphrase?: string;
    agent?: boolean;
    agentSocket?: string;
    connectTimeoutMs?: number;
    execTimeoutMs?: number;
  }

  export function hosts(selector?: string): InventoryHostSummary[];
  export function host(name: string): InventoryHostSummary;
  export function groups(): Record<string, string[]>;
  export function connect(
    name: string,
    overrides?: InventoryConnectOverrides,
  ): SshConnection;
  export function client(
    name: string,
    overrides?: InventoryConnectOverrides,
  ): SshConnection;
}
