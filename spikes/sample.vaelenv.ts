import { defineEnv, env, registerSecret } from "vael:hearth";
import { task, job, setOutput } from "vael:tasks";
import { ensureTool, whichTool } from "vael:tools";
import { get as getSecret } from "vael:vaults";

// Top-level imperative registration also merges into the project manifest
task("lint", {
  description: "Run cargo clippy across the workspace",
  uses: "exec",
  run: "cargo clippy --workspace --all-targets -- -D warnings",
});

job("ci", {
  description: "Full local CI pipeline",
  steps: [
    "lint",
    {
      name: "test",
      uses: "portable",
      run: "cargo test --workspace",
    },
  ],
});

export default defineEnv({
  env: {
    APP_ENV: "development",
    APP_URL: "https://${HOST:-localhost}:${PORT:-8080}",
  },
  dotenv: [
    ".env",
    { path: ".env.local", required: false },
  ],
  path: [
    { prepend: "bin" },
  ],
  tools: [
    {
      id: "ripgrep",
      version: "14.1.0",
      binaries: ["rg"],
    },
  ],
  tasks: {
    verify: {
      description: "Ensure required tool and verify vault secret",
      run() {
        ensureTool("ripgrep");
        const rg = whichTool("rg");
        const token = getSecret("nv://local/dev/api-token");
        registerSecret(token);
        setOutput("rg_path", rg ?? "");
        console.log("Environment:", env.get("APP_ENV"), "rg:", rg);
      },
    },
  },
});
