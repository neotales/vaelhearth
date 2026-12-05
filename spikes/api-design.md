# Milestone 0 Spike: Vaelhearth Embedded VaelJS & Entry Point API Design

This spike validates the interface boundaries before Milestone 1 implementation on `dev`.

## 1. `HostModule` Trait Boundary for `vael:*` Modules

`vaeljs-lite-core 0.0.0-alpha.4` encapsulates `rquickjs::Context` without a public module extension hook. Rather than patching `vaeljs` immediately, `vaelhearth-js` builds directly on the same underlying crates (`rquickjs = "=0.15.0"`, `vaeljs-module-policy`, `vaeljs-builtins`, `vaeljs-std`) and exposes an engine-clean `HostModule` trait:

```rust
pub trait HostModule: Send + Sync {
    /// Canonical specifier, e.g. `"vael:hearth"`, `"vael:tasks"`, `"vael:tools"`, `"vael:vaults"`.
    fn specifier(&self) -> &str;

    /// Named exports exposed on the module namespace and `Vael.getBuiltInModule(...)`.
    fn exports(&self) -> &[&str];

    /// Install the frozen export object onto QuickJS `Ctx`.
    fn install<'js>(&self, ctx: &rquickjs::Ctx<'js>, state: &HostContext) -> rquickjs::Result<rquickjs::Object<'js>>;
}
```

### Module Surface Rules
- **Built-ins only (`vael:*`)**: `node:*`, `npm:`, and `https:`/`gh:`/`jsr:` are disabled in Vaelhearth's embedded JS runtime.
- **Canonical Specifier Precedence**: `vael:*` specifiers resolve in `HostRegistry` + `vaeljs-builtins`/`vaeljs-std` before any path lookup; bare specifiers are rejected cleanly.
- **Erasable TypeScript**: `.ts` and `.mts` files are stripped via `vaeljs_module_policy::typescript::strip_types` while preserving line/column spans.
- **Import Tracking**: The QuickJS `Loader` records every resolved local filesystem path during `.vaelenv.ts` evaluation so M4's content-addressed cache hashes the entry file plus all transitive imports.

## 2. Two-Phase `.vaelenv.ts` Evaluation

`.vaelenv.ts` / `vaelenv.ts` supports both:
1. **Declarative default export (`export default defineEnv({...})`)** — pure JSON-serializable manifest data (`env`, `dotenv`, `path`, `tools`, `vaults`, `tasks`, `jobs`, `workspace`) plus optional JS `run()` callbacks on tasks/steps.
2. **Imperative top-level helpers (`task(name, def)`, `job(name, def)`)** from `vael:tasks` — merged into the same evaluated manifest.

During Phase 1 (metadata load / inspect / validate / plan / cache build):
- JS `run()` functions are serialized as `{ uses: "vaeljs", js_handler: true }` markers; the declarative manifest is cached in `$VAELHEARTH_CACHE_HOME/vaelhearth/eval/<sha256>.json` and can be exported to YAML/JSON/TOML/`.vaelenv`.

During Phase 2 (task/job execution):
- If a task/step has `js_handler: true`, `vaelhearth-js` re-evaluates the `.vaelenv.ts` entry in the resolved task environment and invokes the registered JS `run(ctx)` callback synchronously.

## 3. Inline `use: vaeljs` in YAML / TOML / JSON

```yaml
tasks:
  mine:
    use: vaeljs
    run: |
      import { connectSync } from "vael:ssh";
      // or: import { client } from "vael:ssh"; (alias to connectSync)
```

`vael:ssh` exposes `connectSync` (and a `client` alias pointing to `connectSync` for ergonomic scripting), backed by `vaeljs_std::ssh` (`neotales-ssh`).
