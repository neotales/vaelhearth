# `vaelhearth-policy`

Security policy primitives for Vaelhearth: capability enforcement, automatic secret redaction, and persistent project/SSH trust storage.

## Modules

- **`capability`:** `Capability` (`network`, `fs-write`, `tool-install`, `vault-read`, `vault-write`, `ssh-connect`, `remote-exec`) and `CapabilityPolicy` (`AllowAll` vs `Enforce(BTreeSet<Capability>)`, raising `VH501` on unauthorized access).
- **`redaction`:** `SecretRedactor` tracking known secret values and key-name heuristics (`*_TOKEN`, `*_SECRET`, `*_PASSWORD`, `*_KEY`, etc.) so values mask to `[REDACTED]`.
- **`trust`:** `TrustStore` persisted at `$VAELHEARTH_STATE_HOME/trust.toml`, enforcing `--strict-trust` grants and distinguishing ungranted inventory (`VH502`) from newly added/ungranted SSH hosts (`VH503`).
