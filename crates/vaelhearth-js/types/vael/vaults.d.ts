/**
 * Encrypted secret vault access with automatic log redaction.
 */
declare module "vael:vaults" {
  export function get(uri: string): string;
  export function getMany(uris: string[]): Record<string, string>;
  export function set(uri: string, value: string): void;
  export function remove(uri: string): void;
  export function list(vault: string, prefix?: string): string[];
  export function vaults(): string[];
}
