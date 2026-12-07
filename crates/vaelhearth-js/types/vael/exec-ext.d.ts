/**
 * Vaelhearth portable shell-script extension (`neotales-exec-script`) on `vael:exec`.
 */
declare module "vael:exec" {
  export interface ShellExecOptions {
    cwd?: string;
    env?: Record<string, string>;
    args?: string[];
    failFast?: boolean;
  }

  export interface ShellExecOutput {
    code: number;
    success: boolean;
    stdout: Uint8Array;
    stderr: Uint8Array;
    text(): string;
    stderrText(): string;
  }

  export function shellSync(
    script: string,
    options?: ShellExecOptions,
  ): ShellExecOutput;
}
