# Shared portable `packages` fixture (cross-host QA)

One declaration, three syntaxes, intended to be loaded through **each**
host's real loader by separate cross-host QA (Vaelget and Vaelhearth):

| File | Form |
| --- | --- |
| `vaelenv.ts` | Portable script: `vael:env` `defineConfig`/`definePackages` default export |
| `vaelenv.yaml` | Static YAML |
| `vaelenv.toml` | Static TOML |

The declaration uses only portable-common package forms, in this exact order:

1. Scoped pin: `"neotales/ripgrep@14.1.0"`
2. Provider shorthand: `"brew:jq"`
3. Local path: `"./tools/custom.vpkg"`
4. Detailed spec: `{ id: "neotales/fd", version: "10.0.0", os: ["linux", "macos"] }`

## What QA should compare

Load each file by explicit path in each host and compare the **ordered
package requests before any host lossy conversion** (Vaelhearth converts
to tool declarations, dropping fields such as arch/dependencies/reboot;
Vaelget keeps its machine-profile model). The four requests above must
appear in order with the same ids/packages, exact version strings
(`14.1.0`, `10.0.0`), provider shorthand (`brew`), local path
(`./tools/custom.vpkg`) and OS list (`linux`, `macos`) in every host and
every syntax. Record host-specific normalizations separately; do not
require byte-identical internal models.

Vaelhearth's in-repo parity test
(`shared_packages_ts_yaml_toml_are_identical` in
`crates/vaelhearth-js/tests/vaelenv_adapter.rs`) asserts the three forms
produce identical ordered `(id, version, provider, url)` tuples through
Vaelhearth's own loaders.
