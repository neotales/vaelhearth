// Test-only descendant fixture binary (see the single source of truth in
// `crates/vaelhearth-runtime/src/bin/vh-test-descendant.rs`, included here so
// e2e tests in this package can reach it via `CARGO_BIN_EXE_vh-test-descendant`).
include!("../../../../crates/vaelhearth-runtime/src/bin/vh-test-descendant.rs");
