//! Host-adapter acceptance tests for the shared `vaelenv` crate, driven
//! through the real Vaelhearth loader (`eval_config_file` /
//! `run_ts_task_handler`) against the synthetic fixtures in
//! `tests/fixtures/vaelenv/`.
//!
//! No real user configs or secrets are used: every fixture is a checked-in
//! synthetic file or a tempdir script with sentinel values.

use std::path::{Path, PathBuf};

use vaelhearth_js::{
    VaelJsOptions, eval_config_file, eval_ts_bool_hook, eval_ts_timeout_hook, run_inline_script,
    run_ts_step_handler, run_ts_task_handler,
};

type PackageTuple = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Vec<String>,
);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/vaelenv")
        .join(name)
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vaelenv")
}

fn env_entries<'a>(project: &'a vaelhearth_core::Project, key: &str) -> Vec<&'a str> {
    project
        .environment
        .iter()
        .filter(|entry| entry.key == key)
        .map(|entry| entry.value.as_str())
        .collect()
}

#[test]
fn portable_default_ingests_once_with_tasks() {
    let entry = fixture("portable-default.ts");
    let evaluated = eval_config_file(&entry, VaelJsOptions::new(fixture_root()))
        .expect("portable-only default must evaluate through the real loader");

    // Single ingestion: exactly one env entry and one package request.
    assert_eq!(
        env_entries(&evaluated.project, "PORTABLE_ONLY"),
        ["portable-yes"]
    );
    assert_eq!(evaluated.project.tools.len(), 1);
    assert_eq!(evaluated.project.tools[0].id, "neotales/ripgrep");
    assert!(evaluated.project.tasks.contains_key("portable_check"));
}

#[test]
fn portable_task_handler_runs_through_real_loader() {
    let entry = fixture("portable-default.ts");
    let out = run_ts_task_handler(&entry, "portable_check", VaelJsOptions::new(fixture_root()))
        .expect("portable task handler must register via the default ingestion");
    assert_eq!(
        out.outputs.get("portable_task").map(String::as_str),
        Some("ran")
    );
}

#[test]
fn legacy_only_registration_ignores_default_unchanged() {
    let entry = fixture("legacy-only.ts");
    let evaluated = eval_config_file(&entry, VaelJsOptions::new(fixture_root()))
        .expect("legacy-only register-plus-default must keep legacy behaviour");

    assert_eq!(
        env_entries(&evaluated.project, "LEGACY_ONLY"),
        ["legacy-registered"]
    );
    assert_eq!(
        env_entries(&evaluated.project, "IGNORED_DEFAULT"),
        [] as [&str; 0]
    );
    assert_eq!(evaluated.project.tools.len(), 0);
}

#[test]
fn legacy_task_registration_runs_and_ignores_default() {
    let entry = fixture("legacy-task.ts");
    let evaluated = eval_config_file(&entry, VaelJsOptions::new(fixture_root()))
        .expect("legacy task registration must evaluate");
    assert!(evaluated.project.tasks.contains_key("legacy_task"));
    assert_eq!(
        env_entries(&evaluated.project, "IGNORED_DEFAULT"),
        [] as [&str; 0]
    );

    let out = run_ts_task_handler(&entry, "legacy_task", VaelJsOptions::new(fixture_root()))
        .expect("legacy task handler must run");
    assert_eq!(
        out.outputs.get("legacy_task").map(String::as_str),
        Some("ran")
    );
}

fn assert_mixed_rejected(entry: &Path, sentinels: &[&str]) {
    let err = eval_config_file(entry, VaelJsOptions::new(fixture_root()))
        .expect_err("mixed portable + legacy + default must be rejected");
    let text = format!("{err} {}", err.message);
    assert!(
        text.contains("mixed"),
        "diagnostic must name mixed sources: {err:?}"
    );
    assert!(
        text.contains("vael:env"),
        "diagnostic must name portable source: {err:?}"
    );
    assert!(
        text.contains("legacy"),
        "diagnostic must name legacy source: {err:?}"
    );
    for sentinel in sentinels {
        assert!(
            !text.contains(sentinel),
            "diagnostic must never leak declaration values ({sentinel}): {err:?}"
        );
    }
}

#[test]
fn genuinely_mixed_file_is_rejected() {
    assert_mixed_rejected(
        &fixture("mixed.ts"),
        &["sentinel-legacy-value", "sentinel-portable-value"],
    );
}

#[test]
fn mixed_via_helper_module_is_rejected() {
    assert_mixed_rejected(
        &fixture("mixed-helper-entry.ts"),
        &[
            "sentinel-helper-legacy-value",
            "sentinel-helper-portable-value",
        ],
    );
}

#[test]
fn portable_named_only_ingests_nothing() {
    let entry = fixture("portable-named.ts");
    let evaluated = eval_config_file(&entry, VaelJsOptions::new(fixture_root()))
        .expect("portable named-only file must evaluate with an empty project");
    assert_eq!(
        env_entries(&evaluated.project, "NAMED_ONLY"),
        [] as [&str; 0]
    );
    assert_eq!(evaluated.project.tools.len(), 0);
    assert_eq!(evaluated.project.tasks.len(), 0);
}

#[test]
fn vael_env_shim_is_inert_identity_with_frozen_default() {
    let dir = tempfile::tempdir().unwrap();
    run_inline_script(
        "shim-check",
        r#"
import shimDefault, { defineConfig, definePackages, defineTask } from "vael:env";

const obj = { env: { A: "1" } };
if (defineConfig(obj) !== obj) throw new Error("defineConfig must be identity");
const pkgs = ["x"];
if (definePackages(pkgs) !== pkgs) throw new Error("definePackages must be identity");
if (defineTask(obj) !== obj) throw new Error("defineTask must be identity");
if (!Object.isFrozen(shimDefault)) throw new Error("vael:env default must be frozen");
if (shimDefault.defineConfig !== defineConfig) throw new Error("default helpers must match named");
if (globalThis.__vaelenv_polluted__ !== undefined) throw new Error("shim must install no globals");
"#,
        dir.path(),
        VaelJsOptions::new(dir.path()),
    )
    .expect("inert vael:env shim must evaluate through the real loader");
}

fn write_entry(dir: &Path, name: &str, source: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, source).unwrap();
    path
}

#[test]
fn legacy_handler_reevaluation_runs_default_task_handler() {
    // Pre-adapter re-evaluation semantics (distinct from config load):
    // the object default ingests over the `vael:tasks` registration, so
    // the default's handler is the one that runs at invocation.
    let entry = fixture("handler-task-replacement.ts");
    let out = run_ts_task_handler(&entry, "check", VaelJsOptions::new(fixture_root()))
        .expect("legacy handler re-evaluation must run");
    assert_eq!(
        out.outputs.get("winner").map(String::as_str),
        Some("default")
    );
}

#[test]
fn legacy_handler_reevaluation_runs_default_step_handler() {
    let entry = fixture("handler-step-replacement.ts");
    let out = run_ts_step_handler(&entry, "compile", VaelJsOptions::new(fixture_root()))
        .expect("legacy step re-evaluation must run");
    assert_eq!(
        out.outputs.get("winner").map(String::as_str),
        Some("default")
    );
}

#[test]
fn legacy_handler_reevaluation_runs_default_hooks() {
    let entry = fixture("handler-hook-replacement.ts");
    let root = fixture_root();
    // Registered `if` returns true; the default's replacement returns false.
    assert!(
        !eval_ts_bool_hook(&entry, "task:guarded:if", false, VaelJsOptions::new(&root))
            .expect("legacy hook re-evaluation must run")
    );
    // Registered timeout is 15; the default's replacement is 42.
    assert_eq!(
        eval_ts_timeout_hook(&entry, "task:guarded:timeout", VaelJsOptions::new(&root))
            .expect("legacy timeout re-evaluation must run"),
        Some(42)
    );
}

#[test]
fn mixed_file_is_rejected_on_handler_reevaluation_too() {
    let entry = fixture("mixed.ts");
    let err = run_ts_task_handler(&entry, "anything", VaelJsOptions::new(fixture_root()))
        .expect_err("mixed files must reject on handler re-evaluation as well");
    assert!(
        err.message.contains("mixed"),
        "diagnostic must name mixed sources: {err:?}"
    );
}

#[test]
fn nonportable_nonobject_defaults_are_ignored_on_config_load() {
    // Pre-adapter behaviour restored: defaults that do not convert to an
    // object are silently ignored with no `vael:env` in the graph.
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in [
        ("null-default.ts", "export default null;\n"),
        ("undefined-default.ts", "export default undefined;\n"),
        ("number-default.ts", "export default 42;\n"),
        (
            "legacy-null-default.ts",
            "import { defineConfig } from \"vael:hearth\";\n\
             defineConfig({ env: { LEGACY: \"kept\" } });\n\
             export default null;\n",
        ),
    ] {
        let entry = write_entry(dir.path(), name, source);
        let evaluated = eval_config_file(&entry, VaelJsOptions::new(dir.path()))
            .unwrap_or_else(|e| panic!("{name} must keep legacy ignore behaviour: {e:?}"));
        assert_eq!(evaluated.project.tools.len(), 0, "{name}");
        if name == "legacy-null-default.ts" {
            assert_eq!(env_entries(&evaluated.project, "LEGACY"), ["kept"]);
        }
    }
}

#[test]
fn legacy_handler_nonobject_default_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write_entry(
        dir.path(),
        "legacy-handler-null.ts",
        "import { task } from \"vael:tasks\";\n\
         task(\"only\", { run() { return { winner: \"registered\" }; } });\n\
         export default null;\n",
    );
    let out = run_ts_task_handler(&entry, "only", VaelJsOptions::new(dir.path()))
        .expect("non-object default must not break legacy handler re-evaluation");
    assert_eq!(
        out.outputs.get("winner").map(String::as_str),
        Some("registered")
    );
}

#[test]
fn portable_nonobject_default_is_rejected_on_new_door() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write_entry(
        dir.path(),
        "portable-null-default.ts",
        "import { defineConfig } from \"vael:env\";\n\
         void defineConfig;\n\
         export default null;\n",
    );
    let err = eval_config_file(&entry, VaelJsOptions::new(dir.path()))
        .expect_err("portable-only non-object default must fail closed");
    assert!(
        err.message.contains("must be a config object"),
        "got: {err:?}"
    );
    assert_eq!(
        err.category,
        vaelhearth_core::DiagnosticCategory::Validation
    );
}

#[test]
fn mixed_nonobject_default_rejects_as_mixed_before_conversion() {
    // Presence-based mixed detection runs before any value conversion:
    // even a `null` default is a mixed-source rejection, not a shape error.
    let dir = tempfile::tempdir().unwrap();
    let entry = write_entry(
        dir.path(),
        "mixed-null-default.ts",
        "import { defineConfig as legacyDefine } from \"vael:hearth\";\n\
         import { defineConfig as portableDefine } from \"vael:env\";\n\
         void portableDefine;\n\
         legacyDefine({ env: { LEGACY: \"x\" } });\n\
         export default null;\n",
    );
    let err = eval_config_file(&entry, VaelJsOptions::new(dir.path()))
        .expect_err("mixed null default must reject as mixed");
    assert!(err.message.contains("mixed"), "got: {err:?}");
    assert!(
        !err.message.contains("must be a config object"),
        "mixed detection must precede conversion: {err:?}"
    );
}

#[test]
fn shared_packages_ts_yaml_toml_are_identical() {
    // Cross-format parity within Vaelhearth for the shared fixture: the
    // TS, YAML and TOML forms must produce identical ordered package
    // requests. (Cross-host comparison against Vaelget is separate QA
    // against this same fixture directory; see its README.)
    let dir = fixture("shared-packages");
    let root = fixture_root();

    let ts = eval_config_file(&dir.join("vaelenv.ts"), VaelJsOptions::new(&root))
        .expect("shared TS fixture must evaluate");
    let yaml = vaelhearth_config::parse_static_file(&dir.join("vaelenv.yaml"))
        .expect("shared YAML parses");
    let toml = vaelhearth_config::parse_static_file(&dir.join("vaelenv.toml"))
        .expect("shared TOML parses");

    let tuples = |project: &vaelhearth_core::Project| {
        project
            .tools
            .iter()
            .map(|tool| {
                (
                    tool.id.clone(),
                    tool.version.clone(),
                    tool.provider.clone(),
                    tool.url.clone(),
                    tool.os.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let (ts_t, yaml_t, toml_t) = (tuples(&ts.project), tuples(&yaml), tuples(&toml));
    assert_eq!(ts_t, yaml_t, "YAML must match TS ordered requests");
    assert_eq!(ts_t, toml_t, "TOML must match TS ordered requests");

    // Explicit expected requests (scoped pin, provider shorthand,
    // local path, detailed spec) so drift is visible, not just parity.
    let expected: Vec<PackageTuple> = vec![
        (
            "neotales/ripgrep".into(),
            Some("14.1.0".into()),
            Some("vpkg".into()),
            None,
            Vec::new(),
        ),
        ("jq".into(), None, Some("brew".into()), None, Vec::new()),
        (
            "local/custom".into(),
            None,
            Some("vpkg".into()),
            Some("tools/custom.vpkg".into()),
            Vec::new(),
        ),
        (
            "neotales/fd".into(),
            Some("10.0.0".into()),
            Some("vpkg".into()),
            None,
            vec!["linux".into(), "macos".into()],
        ),
    ];
    assert_eq!(ts_t, expected);
}
