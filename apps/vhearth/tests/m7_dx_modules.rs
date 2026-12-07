use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use vaeljs_npm::{
    CasStore, DEFAULT_REGISTRY_ORIGIN, LOCKFILE_NAME, LockedPackage, Lockfile, PackageTree,
    TreeFileEntry, sha256_hex,
};

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn run_vh(cwd: &Path, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(vh_bin());
    cmd.current_dir(cwd).args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn seed_offline_npm_pkg(
    project_root: &Path,
    cas_root: &Path,
    pkg_name: &str,
    version: &str,
    files_map: &[(&str, &[u8])],
) {
    let cas = CasStore::new(cas_root);
    cas.ensure_layout().unwrap();
    let mut files = BTreeMap::new();
    for (rel, bytes) in files_map {
        let digest = cas.write_verified(bytes).unwrap();
        files.insert(
            (*rel).to_owned(),
            TreeFileEntry {
                sha256: digest.sha256,
                size: digest.size,
            },
        );
    }
    let integrity = format!("sha512-{}==", "A".repeat(86));
    let tree = PackageTree {
        version: 1,
        integrity: integrity.clone(),
        files,
        skipped_native: Vec::new(),
        has_binding_gyp: false,
        tree_sha256: String::new(),
    };
    let tree_bytes = serde_json::to_vec(&tree).unwrap();
    let tree_sha = sha256_hex(&tree_bytes);
    let trees_dir = cas.npm_origin_dir(DEFAULT_REGISTRY_ORIGIN).join("trees");
    std::fs::create_dir_all(&trees_dir).unwrap();
    let tree_path = trees_dir.join(format!("sha512-{}.tree", "00".repeat(64)));
    std::fs::write(tree_path, &tree_bytes).unwrap();

    let key = format!("{pkg_name}@{version}");
    let mut lockfile = Lockfile::new();
    lockfile.specifiers.insert(key.clone(), key.clone());
    lockfile.packages.insert(
        key,
        LockedPackage {
            version: version.to_owned(),
            integrity,
            tree_sha256: Some(tree_sha),
            tarball_url: format!("{DEFAULT_REGISTRY_ORIGIN}/{pkg_name}/-/{pkg_name}-{version}.tgz"),
            dependencies: BTreeMap::new(),
        },
    );
    lockfile
        .write_atomic(&project_root.join(LOCKFILE_NAME))
        .unwrap();
}

#[test]
fn init_ts_and_types_cli_provide_zero_extension_intellisense() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let cache_str = cache_dir.path().to_string_lossy().into_owned();
    let envs = [("VAELHEARTH_CACHE_HOME", cache_str.as_str())];

    let init_out = run_vh(dir.path(), &envs, &["init", "--kind", "ts"]);
    assert!(init_out.status.success(), "init failed: {init_out:?}");
    assert!(dir.path().join(".vaelenv.ts").is_file());
    assert!(dir.path().join(".vaelhearth/types/index.d.ts").is_file());
    assert!(dir.path().join(".vaelhearth/types/globals.d.ts").is_file());
    assert!(
        dir.path()
            .join(".vaelhearth/types/vael/hearth.d.ts")
            .is_file()
    );
    assert!(
        dir.path()
            .join(".vaelhearth/types/vael/resilience.d.ts")
            .is_file()
    );
    assert!(dir.path().join("tsconfig.json").is_file());

    let tsconfig_raw = std::fs::read_to_string(dir.path().join("tsconfig.json")).unwrap();
    assert!(tsconfig_raw.contains(".vaelhearth/types/**/*.d.ts"));
    assert!(tsconfig_raw.contains("allowImportingTsExtensions"));

    let val_out = run_vh(dir.path(), &envs, &["validate"]);
    assert!(val_out.status.success(), "validate failed: {val_out:?}");

    let run_out = run_vh(dir.path(), &envs, &["run", "hello"]);
    assert!(run_out.status.success(), "run hello failed: {run_out:?}");
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(stdout.contains("hello from"), "{stdout}");

    let types_out = run_vh(dir.path(), &envs, &["types"]);
    assert!(types_out.status.success(), "vh types failed: {types_out:?}");
    let dts_bundle = String::from_utf8_lossy(&types_out.stdout);
    assert!(dts_bundle.contains("declare module \"vael:hearth\""));
    assert!(dts_bundle.contains("declare module \"vael:tasks\""));
    assert!(dts_bundle.contains("declare module \"vael:resilience\""));
    assert!(dts_bundle.contains("declare module \"vael:results\""));
    assert!(dts_bundle.contains("declare module \"vael:error\""));
    assert!(dts_bundle.contains("export function shellSync"));
    assert!(!dts_bundle.contains("declare module \"node:"));

    let custom_out = run_vh(
        dir.path(),
        &envs,
        &["types", "init", "--out", "custom-types", "--force"],
    );
    assert!(
        custom_out.status.success(),
        "types init failed: {custom_out:?}"
    );
    assert!(dir.path().join("custom-types/index.d.ts").is_file());
    let updated_tsconfig = std::fs::read_to_string(dir.path().join("tsconfig.json")).unwrap();
    assert!(updated_tsconfig.contains("custom-types/**/*.d.ts"));
}

#[test]
fn example_ts_intellisense_validates_runs_and_has_synced_dts() {
    let example_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/ts-intellisense")
        .canonicalize()
        .unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let cache_str = cache_dir.path().to_string_lossy().into_owned();
    let envs = [("VAELHEARTH_CACHE_HOME", cache_str.as_str())];

    let val_out = run_vh(&example_dir, &envs, &["validate"]);
    assert!(
        val_out.status.success(),
        "example validate failed: {val_out:?}"
    );

    let run_out = run_vh(&example_dir, &envs, &["run", "check", "--format", "json"]);
    assert!(
        run_out.status.success(),
        "example run check failed: {run_out:?}"
    );
    let run_json: serde_json::Value = serde_json::from_slice(&run_out.stdout).unwrap();
    assert_eq!(run_json["tasks"][0]["outcome"], "succeeded");
    assert_eq!(run_json["tasks"][0]["outputs"]["mode"], "dev");

    let job_out = run_vh(
        &example_dir,
        &envs,
        &["job", "run", "verify", "--format", "json"],
    );
    assert!(
        job_out.status.success(),
        "example job verify failed: {job_out:?}"
    );
    let job_json: serde_json::Value = serde_json::from_slice(&job_out.stdout).unwrap();
    assert_eq!(job_json["steps"][0]["outcome"], "succeeded");
    assert_eq!(job_json["steps"][1]["step_id"], "summary");
    assert_eq!(job_json["steps"][1]["outcome"], "succeeded");

    let checked_in = std::fs::read_to_string(example_dir.join("types/vaelhearth.d.ts")).unwrap();
    assert_eq!(checked_in, vaelhearth_js::dts::render_bundle());
}

#[test]
fn cli_npm_and_github_module_policy_precedence_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_home = tempfile::tempdir().unwrap();
    let cache_home = tempfile::tempdir().unwrap();
    let cas_root = cache_home.path().join("npm-packages");

    seed_offline_npm_pkg(
        dir.path(),
        &cas_root,
        "acme-cli-helper",
        "1.0.0",
        &[
            (
                "package.json",
                br#"{"name":"acme-cli-helper","version":"1.0.0","type":"module","exports":"./index.js"}"#,
            ),
            ("index.js", b"export function label() { return 'npm-cli-ok'; }\n"),
        ],
    );

    std::fs::write(
        dir.path().join(".vaelenv.ts"),
        r#"
import { defineConfig } from "vael:hearth";
import { task } from "vael:tasks";
import { label } from "npm:acme-cli-helper@1.0.0";

task("greet", {
  run() {
    return { greeting: label() };
  },
});

export default defineConfig({
  env: { APP_ENV: "test" },
});
"#,
    )
    .unwrap();

    let cfg_str = cfg_home.path().to_string_lossy().into_owned();
    let cache_str = cache_home.path().to_string_lossy().into_owned();
    let base_envs = [
        ("VAELHEARTH_CONFIG_HOME", cfg_str.as_str()),
        ("VAELHEARTH_CACHE_HOME", cache_str.as_str()),
        ("VAELHEARTH_ALLOW_NPM", ""),
        ("VAELHEARTH_ALLOW_GITHUB", ""),
    ];

    // 1. Denied by default.
    let denied = run_vh(dir.path(), &base_envs, &["--offline", "run", "greet"]);
    assert!(!denied.status.success());
    let denied_err = String::from_utf8_lossy(&denied.stderr);
    assert!(denied_err.contains("--allow-npm"), "{denied_err}");

    // 2. Allowed via CLI flag `--allow-npm`.
    let cli_ok = run_vh(
        dir.path(),
        &base_envs,
        &[
            "--allow-npm",
            "--offline",
            "run",
            "greet",
            "--format",
            "json",
        ],
    );
    assert!(
        cli_ok.status.success(),
        "cli --allow-npm failed: {cli_ok:?}"
    );
    let cli_json: serde_json::Value = serde_json::from_slice(&cli_ok.stdout).unwrap();
    assert_eq!(cli_json["tasks"][0]["outputs"]["greeting"], "npm-cli-ok");

    // 3. Allowed via env var, overridden cleanly by `--no-npm`.
    let env_envs = [
        ("VAELHEARTH_CONFIG_HOME", cfg_str.as_str()),
        ("VAELHEARTH_CACHE_HOME", cache_str.as_str()),
        ("VAELHEARTH_ALLOW_NPM", "1"),
    ];
    let env_ok = run_vh(dir.path(), &env_envs, &["--offline", "run", "greet"]);
    assert!(env_ok.status.success(), "env allow_npm failed: {env_ok:?}");
    let cli_no = run_vh(
        dir.path(),
        &env_envs,
        &["--no-npm", "--offline", "run", "greet"],
    );
    assert!(!cli_no.status.success(), "--no-npm must override env var");

    // 4. Allowed via global `vh config set --global js.allow_npm true`.
    let set_cfg = run_vh(
        dir.path(),
        &base_envs,
        &["config", "set", "--global", "js.allow_npm", "true"],
    );
    assert!(set_cfg.status.success(), "config set failed: {set_cfg:?}");
    let cfg_ok = run_vh(dir.path(), &base_envs, &["--offline", "run", "greet"]);
    assert!(
        cfg_ok.status.success(),
        "global config allow_npm failed: {cfg_ok:?}"
    );
    let cfg_override_no = run_vh(
        dir.path(),
        &base_envs,
        &["--no-npm", "--offline", "run", "greet"],
    );
    assert!(
        !cfg_override_no.status.success(),
        "--no-npm must override global config"
    );
}

#[test]
fn cli_github_module_policy_gating_end_to_end() {
    let cfg_home = tempfile::tempdir().unwrap();
    let cache_home = tempfile::tempdir().unwrap();
    let gh_dir = tempfile::tempdir().unwrap();
    let cfg_str = cfg_home.path().to_string_lossy().into_owned();
    let cache_str = cache_home.path().to_string_lossy().into_owned();
    let base_envs = [
        ("VAELHEARTH_CONFIG_HOME", cfg_str.as_str()),
        ("VAELHEARTH_CACHE_HOME", cache_str.as_str()),
        ("VAELHEARTH_ALLOW_NPM", ""),
        ("VAELHEARTH_ALLOW_GITHUB", ""),
    ];

    std::fs::write(
        gh_dir.path().join(".vaelenv.ts"),
        r#"
import { x } from "gh:acme/demo@v1.0.0/mod.ts";
export default { env: { X: String(x) } };
"#,
    )
    .unwrap();
    let gh_denied = run_vh(gh_dir.path(), &base_envs, &["--offline", "validate"]);
    assert!(!gh_denied.status.success());
    let gh_denied_err = String::from_utf8_lossy(&gh_denied.stderr);
    assert!(gh_denied_err.contains("--allow-github"), "{gh_denied_err}");

    let gh_past_policy = run_vh(
        gh_dir.path(),
        &base_envs,
        &["--allow-github", "--offline", "validate"],
    );
    assert!(!gh_past_policy.status.success());
    let gh_past_err = String::from_utf8_lossy(&gh_past_policy.stderr);
    assert!(
        !gh_past_err.contains("GitHub remote module loading is disabled"),
        "expected policy check to pass into offline cache miss, got: {gh_past_err}"
    );
}
