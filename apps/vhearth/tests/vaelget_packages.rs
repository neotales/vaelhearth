use std::path::Path;
use std::process::Command;

use vaelget_config::project_storage_key;
use vaelget_core::{InstallJournal, InstallScope, InstalledVersion, PackageId};

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

struct VersionSetup<'a> {
    id: &'a str,
    version: &'a str,
    active: bool,
    bins: &'a [&'a str],
    env_records: Vec<serde_json::Value>,
}

fn setup_vaelget_project_db(
    vael_data_home: &Path,
    project_root: &Path,
    versions: &[VersionSetup<'_>],
) {
    let key = project_storage_key(project_root).unwrap();
    let state_dir = vael_data_home.join("projects").join(key);
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut store = vaelget_state::StateStore::open(state_dir.join("state.sqlite")).unwrap();

    for ver in versions {
        let package_id = PackageId::new(ver.id).unwrap();
        let install_dir = vael_data_home
            .join("installs")
            .join("vpkg")
            .join(package_id.scope())
            .join(package_id.name())
            .join(ver.version);
        let bin_dir = install_dir.join("bin");
        let app_bin_dir = install_dir.join("app").join("bin");
        let env_dir = install_dir.join("env");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&app_bin_dir).unwrap();
        std::fs::create_dir_all(&env_dir).unwrap();

        let mut records = vec![serde_json::json!({
            "path": app_bin_dir.to_string_lossy().as_ref()
        })];
        records.extend(ver.env_records.iter().cloned());
        std::fs::write(
            env_dir.join(format!("vaelget-{}.json", package_id.file_slug())),
            serde_json::to_vec_pretty(&records).unwrap(),
        )
        .unwrap();

        InstallJournal::record_version(
            &mut store,
            &InstalledVersion {
                id: ver.id.to_owned(),
                version: ver.version.to_owned(),
                scope: InstallScope::Project,
                kind: "package".to_owned(),
                source: "local".to_owned(),
                manifest_sha256: "deadbeef".to_owned(),
                install_dir: install_dir.to_string_lossy().into_owned(),
                bins: ver.bins.iter().map(|b| (*b).to_owned()).collect(),
                active: ver.active,
                installed_at: "1700000000".to_owned(),
            },
            &[],
        )
        .unwrap();
    }
}

#[test]
fn untrusted_directory_without_state_sqlite_activates_zero_vaelget_entries() {
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let user_bin = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();

    std::fs::write(
        proj.path().join("vaelenv.yaml"),
        "format_version: 1\npackages:\n  - neotales/ripgrep@14.1.0\n",
    )
    .unwrap();

    let out = Command::new(vh_bin())
        .current_dir(proj.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("VAELHEARTH_USER_BIN", user_bin.path())
        .args(["shell", "activate", "bash", "--hook"])
        .output()
        .unwrap();
    assert!(out.status.success(), "hook failed: {out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("__VH_PREV_MANAGED_ENV"),
        "unexpected managed env diff: {stdout}"
    );
    assert!(
        !stdout.contains("__VH_PREV_TOOL_PATHS"),
        "unexpected path diff: {stdout}"
    );

    let entries: Vec<String> = std::fs::read_dir(proj.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["vaelenv.yaml"]);
    assert_eq!(std::fs::read_dir(user_bin.path()).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(vh_data.path()).unwrap().count(), 0);
}

#[test]
fn activate_and_deactivate_honor_host_vaelget_project_precedence_yaml() {
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let proj_yaml = tempfile::tempdir().unwrap();

    let jdk_home = vael_home
        .path()
        .join("installs/vpkg/adoptium/jdk/21.0.0/app")
        .to_string_lossy()
        .into_owned();

    setup_vaelget_project_db(
        vael_home.path(),
        proj_yaml.path(),
        &[VersionSetup {
            id: "adoptium/jdk",
            version: "21.0.0",
            active: true,
            bins: &["java"],
            env_records: vec![
                serde_json::json!({ "key": "JAVA_HOME", "value": jdk_home, "op": "set" }),
                serde_json::json!({ "key": "OVERRIDE_ME", "value": "from_vaelget", "op": "set" }),
                serde_json::json!({ "key": "EXISTING_DEFAULT", "value": "fallback", "op": "default" }),
                serde_json::json!({ "key": "PROJECT_CACHE", "value": "{{project_dir}}/.cache", "op": "set" }),
            ],
        }],
    );

    std::fs::write(
        proj_yaml.path().join("vaelenv.yaml"),
        "format_version: 1\npackages:\n  \"adoptium/jdk\": \"21.0.0\"\nenv:\n  OVERRIDE_ME: from_project_yaml\n  DERIVED_JAVA: \"$JAVA_HOME/bin\"\n",
    )
    .unwrap();

    let act = Command::new(vh_bin())
        .current_dir(proj_yaml.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("JAVA_HOME", "/host/java")
        .env("OVERRIDE_ME", "host_val")
        .env("EXISTING_DEFAULT", "keep_me")
        .args(["shell", "activate", "bash"])
        .output()
        .unwrap();
    assert!(act.status.success(), "activate failed: {act:?}");
    let act_out = String::from_utf8_lossy(&act.stdout);
    assert!(act_out.contains(&format!("export JAVA_HOME='{jdk_home}'")));
    assert!(act_out.contains("export OVERRIDE_ME='from_project_yaml'"));
    assert!(act_out.contains(&format!("export DERIVED_JAVA='{jdk_home}/bin'")));
    let project_cache_line = act_out
        .lines()
        .find(|line| line.starts_with("export PROJECT_CACHE="))
        .expect("missing PROJECT_CACHE export");
    let emitted_cache = project_cache_line
        .strip_prefix("export PROJECT_CACHE='")
        .and_then(|rest| rest.strip_suffix('\''))
        .expect("unexpected PROJECT_CACHE export format");
    let cache_path = Path::new(emitted_cache);
    assert_eq!(
        cache_path.file_name().and_then(|s| s.to_str()),
        Some(".cache")
    );
    assert_eq!(
        std::fs::canonicalize(cache_path.parent().unwrap()).unwrap(),
        std::fs::canonicalize(proj_yaml.path()).unwrap()
    );
    assert!(!act_out.contains("EXISTING_DEFAULT"));

    let deact = Command::new(vh_bin())
        .current_dir(proj_yaml.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("JAVA_HOME", "/host/java")
        .env("OVERRIDE_ME", "host_val")
        .env("EXISTING_DEFAULT", "keep_me")
        .args(["shell", "activate", "bash", "--deactivate"])
        .output()
        .unwrap();
    assert!(deact.status.success(), "deactivate failed: {deact:?}");
    let deact_out = String::from_utf8_lossy(&deact.stdout);
    assert!(deact_out.contains("export JAVA_HOME='/host/java'"));
    assert!(deact_out.contains("export OVERRIDE_ME='host_val'"));
    assert!(deact_out.contains("unset PROJECT_CACHE"));
    assert!(deact_out.contains("unset DERIVED_JAVA"));
}

#[test]
fn activate_honors_host_vaelget_project_precedence_ts() {
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let proj_ts = tempfile::tempdir().unwrap();

    let jdk_home_ts = vael_home
        .path()
        .join("installs/vpkg/adoptium/jdk/21.0.0/app")
        .to_string_lossy()
        .into_owned();

    setup_vaelget_project_db(
        vael_home.path(),
        proj_ts.path(),
        &[VersionSetup {
            id: "adoptium/jdk",
            version: "21.0.0",
            active: true,
            bins: &["java"],
            env_records: vec![
                serde_json::json!({ "key": "JAVA_HOME", "value": jdk_home_ts, "op": "set" }),
                serde_json::json!({ "key": "OVERRIDE_ME", "value": "from_vaelget", "op": "set" }),
            ],
        }],
    );
    std::fs::write(
        proj_ts.path().join(".vaelenv.ts"),
        r#"
import { defineConfig } from "vael:hearth";
export default defineConfig({
  packages: ["adoptium/jdk@21.0.0"],
  env: {
    OVERRIDE_ME: "from_project_ts",
    DERIVED_JAVA: "$JAVA_HOME/bin",
  },
});
"#,
    )
    .unwrap();
    let act_ts = Command::new(vh_bin())
        .current_dir(proj_ts.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("JAVA_HOME", "/host/java")
        .env("OVERRIDE_ME", "host_val")
        .args(["shell", "activate", "bash"])
        .output()
        .unwrap();
    assert!(act_ts.status.success(), "ts activate failed: {act_ts:?}");
    let act_ts_out = String::from_utf8_lossy(&act_ts.stdout);
    assert!(act_ts_out.contains("export OVERRIDE_ME='from_project_ts'"));
    assert!(act_ts_out.contains(&format!("export DERIVED_JAVA='{jdk_home_ts}/bin'")));
}

#[cfg(unix)]
fn setup_cd_hook_projects(vael_home: &Path, proj_a: &Path, proj_b: &Path, untrusted: &Path) {
    let jdk21_install = vael_home.join("installs/vpkg/adoptium/jdk/21.0.0");
    let jdk17_install = vael_home.join("installs/vpkg/adoptium/jdk/17.0.0");

    setup_vaelget_project_db(
        vael_home,
        proj_a,
        &[VersionSetup {
            id: "adoptium/jdk",
            version: "21.0.0",
            active: true,
            bins: &["java"],
            env_records: vec![
                serde_json::json!({
                    "key": "JAVA_HOME",
                    "value": jdk21_install.join("app").to_string_lossy().as_ref(),
                    "op": "set"
                }),
                serde_json::json!({
                    "key": "PKG_CONFIG_PATH",
                    "value": jdk21_install.join("app/lib/pkgconfig").to_string_lossy().as_ref(),
                    "op": "prepend_path"
                }),
                serde_json::json!({
                    "key": "EXISTING_DEFAULT",
                    "value": "fallback_a",
                    "op": "default"
                }),
                serde_json::json!({
                    "key": "OVERRIDE_ME",
                    "value": "from_vpkg_a",
                    "op": "set"
                }),
                serde_json::json!({
                    "key": "PROJECT_CACHE",
                    "value": "{{project_dir}}/.cache",
                    "op": "set"
                }),
            ],
        }],
    );
    std::fs::write(
        proj_a.join("vaelenv.yaml"),
        "format_version: 1\npackages:\n  - adoptium/jdk@21.0.0\nenv:\n  OVERRIDE_ME: from_project_a\n  PROJ_ONLY: a_only\n",
    )
    .unwrap();

    setup_vaelget_project_db(
        vael_home,
        proj_b,
        &[VersionSetup {
            id: "adoptium/jdk",
            version: "17.0.0",
            active: true,
            bins: &["java"],
            env_records: vec![
                serde_json::json!({
                    "key": "JAVA_HOME",
                    "value": jdk17_install.join("app").to_string_lossy().as_ref(),
                    "op": "set"
                }),
                serde_json::json!({
                    "key": "PROJ_B_ONLY",
                    "value": "b_only",
                    "op": "set"
                }),
            ],
        }],
    );
    std::fs::write(
        proj_b.join("vaelenv.yaml"),
        "format_version: 1\npackages:\n  - adoptium/jdk@17.0.0\n",
    )
    .unwrap();

    std::fs::write(
        untrusted.join("vaelenv.yaml"),
        "format_version: 1\npackages:\n  - evil/pkg@1.0.0\n",
    )
    .unwrap();
}

#[cfg(unix)]
fn build_cd_hook_bash_script(
    host_dir: &Path,
    proj_a: &Path,
    proj_b: &Path,
    untrusted: &Path,
    jdk21_install: &Path,
    jdk17_install: &Path,
) -> String {
    let proj_a_canon = std::fs::canonicalize(proj_a).unwrap();
    format!(
        r#"
set -euo pipefail
VH={vh}
cd {host}
eval "$("$VH" shell activate bash --hook)"
[[ "$JAVA_HOME" == "/host/java" ]]
[[ "$PKG_CONFIG_PATH" == "/host/pkgconfig" ]]
[[ "$EXISTING_DEFAULT" == "keep_me" ]]
[[ "$OVERRIDE_ME" == "host_val" ]]
[[ -z "${{__VH_PREV_MANAGED_ENV:-}}" ]]

cd {proj_a}
eval "$("$VH" shell activate bash --hook)"
[[ "$JAVA_HOME" == "{jdk21_app}" ]]
[[ "$PKG_CONFIG_PATH" == "{jdk21_pc}:/host/pkgconfig" ]]
[[ "$EXISTING_DEFAULT" == "keep_me" ]]
[[ "$OVERRIDE_ME" == "from_project_a" ]]
[[ "$PROJECT_CACHE" == "{proj_a_str}/.cache" ]]
[[ "$PROJ_ONLY" == "a_only" ]]
[[ "$PATH" == "{jdk21_app_bin}:{jdk21_bin}:"* ]]
[[ -n "${{__VH_PREV_MANAGED_ENV:-}}" ]]
[[ -n "${{__VH_PREV_TOOL_PATHS:-}}" ]]

DIFF_AGAIN="$("$VH" shell activate bash --hook)"
[[ -z "$DIFF_AGAIN" ]]

cd {proj_b}
eval "$("$VH" shell activate bash --hook)"
[[ "$JAVA_HOME" == "{jdk17_app}" ]]
[[ "$PROJ_B_ONLY" == "b_only" ]]
[[ "$PKG_CONFIG_PATH" == "/host/pkgconfig" ]]
[[ "$OVERRIDE_ME" == "host_val" ]]
[[ "${{PROJECT_CACHE-__UNSET__}}" == "__UNSET__" ]]
[[ "${{PROJ_ONLY-__UNSET__}}" == "__UNSET__" ]]
[[ "$PATH" == "{jdk17_app_bin}:{jdk17_bin}:"* ]]
[[ "$PATH" != *"{jdk21_bin}"* ]]

cd {untrusted}
eval "$("$VH" shell activate bash --hook)"
[[ "$JAVA_HOME" == "/host/java" ]]
[[ "$PKG_CONFIG_PATH" == "/host/pkgconfig" ]]
[[ "$EXISTING_DEFAULT" == "keep_me" ]]
[[ "$OVERRIDE_ME" == "host_val" ]]
[[ "$PATH" == "/usr/bin:/bin" ]]
[[ "${{PROJ_B_ONLY-__UNSET__}}" == "__UNSET__" ]]
[[ "${{__VH_PREV_MANAGED_ENV-__UNSET__}}" == "__UNSET__" ]]
[[ "${{__VH_PREV_TOOL_PATHS-__UNSET__}}" == "__UNSET__" ]]
"#,
        vh = shell_quote(vh_bin()),
        host = shell_quote(&host_dir.to_string_lossy()),
        proj_a = shell_quote(&proj_a.to_string_lossy()),
        proj_b = shell_quote(&proj_b.to_string_lossy()),
        untrusted = shell_quote(&untrusted.to_string_lossy()),
        proj_a_str = proj_a_canon.display(),
        jdk21_app = jdk21_install.join("app").display(),
        jdk21_pc = jdk21_install.join("app/lib/pkgconfig").display(),
        jdk21_bin = jdk21_install.join("bin").display(),
        jdk21_app_bin = jdk21_install.join("app/bin").display(),
        jdk17_app = jdk17_install.join("app").display(),
        jdk17_bin = jdk17_install.join("bin").display(),
        jdk17_app_bin = jdk17_install.join("app/bin").display(),
    )
}

#[cfg(unix)]
#[test]
fn bash_cd_hook_enter_switch_and_leave_restores_exact_host_env() {
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let user_bin = tempfile::tempdir().unwrap();
    let host_dir = tempfile::tempdir().unwrap();
    let proj_a = tempfile::tempdir().unwrap();
    let proj_b = tempfile::tempdir().unwrap();
    let untrusted = tempfile::tempdir().unwrap();

    setup_cd_hook_projects(
        vael_home.path(),
        proj_a.path(),
        proj_b.path(),
        untrusted.path(),
    );
    let jdk21_install = vael_home.path().join("installs/vpkg/adoptium/jdk/21.0.0");
    let jdk17_install = vael_home.path().join("installs/vpkg/adoptium/jdk/17.0.0");
    let script = build_cd_hook_bash_script(
        host_dir.path(),
        proj_a.path(),
        proj_b.path(),
        untrusted.path(),
        &jdk21_install,
        &jdk17_install,
    );

    let out = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("VAELHEARTH_USER_BIN", user_bin.path())
        .env("JAVA_HOME", "/host/java")
        .env("PKG_CONFIG_PATH", "/host/pkgconfig")
        .env("EXISTING_DEFAULT", "keep_me")
        .env("OVERRIDE_ME", "host_val")
        .env("PATH", "/usr/bin:/bin")
        .env_remove("__VH_PREV_MANAGED_ENV")
        .env_remove("__VH_PREV_TOOL_PATHS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bash cd hook test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let proj_a_entries: Vec<String> = std::fs::read_dir(proj_a.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(proj_a_entries, vec!["vaelenv.yaml"]);
    assert_eq!(std::fs::read_dir(user_bin.path()).unwrap().count(), 0);
}

#[cfg(unix)]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[test]
fn vh_tool_exec_runs_vaelget_binary_with_merged_environment() {
    use std::fs;
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let install_dir = vael_home.path().join("installs/vpkg/adoptium/jdk/21.0.0");

    setup_vaelget_project_db(
        vael_home.path(),
        proj.path(),
        &[VersionSetup {
            id: "adoptium/jdk",
            version: "21.0.0",
            active: true,
            bins: &["show-env"],
            env_records: vec![
                serde_json::json!({
                    "key": "JAVA_HOME",
                    "value": install_dir.join("app").to_string_lossy().as_ref(),
                    "op": "set"
                }),
                serde_json::json!({
                    "key": "OVERRIDE_ME",
                    "value": "from_vaelget",
                    "op": "set"
                }),
                serde_json::json!({
                    "key": "PROJECT_CACHE",
                    "value": "{{project_dir}}/.cache",
                    "op": "set"
                }),
            ],
        }],
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin_path = install_dir.join("bin/show-env");
        fs::write(
            &bin_path,
            "#!/usr/bin/env sh\nprintf '%s|%s|%s\\n' \"$JAVA_HOME\" \"$OVERRIDE_ME\" \"$PROJECT_CACHE\"\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin_path, perms).unwrap();
    }
    #[cfg(windows)]
    {
        let bin_path = install_dir.join("bin/show-env.cmd");
        fs::write(
            &bin_path,
            "@echo off\r\necho %JAVA_HOME%^|%OVERRIDE_ME%^|%PROJECT_CACHE%\r\n",
        )
        .unwrap();
    }

    std::fs::write(
        proj.path().join("vaelenv.yaml"),
        "format_version: 1\npackages:\n  - adoptium/jdk@21.0.0\nenv:\n  OVERRIDE_ME: from_project_yaml\n",
    )
    .unwrap();

    let out = Command::new(vh_bin())
        .current_dir(proj.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("JAVA_HOME", "/host/java")
        .env("OVERRIDE_ME", "host_val")
        .args(["tool", "exec", "--", "show-env"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "vh tool exec failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = stdout.trim().split('|').collect();
    assert_eq!(parts.len(), 3, "unexpected output: {stdout}");
    assert_eq!(parts[0], install_dir.join("app").to_string_lossy());
    assert_eq!(parts[1], "from_project_yaml");
    let cache_path = Path::new(parts[2]);
    assert_eq!(
        cache_path.file_name().and_then(|s| s.to_str()),
        Some(".cache")
    );
    assert_eq!(
        std::fs::canonicalize(cache_path.parent().unwrap()).unwrap(),
        std::fs::canonicalize(proj.path()).unwrap()
    );
}

#[test]
fn vh_tool_plan_lock_and_verify_handle_vpkg_packages_without_vh344() {
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();

    std::fs::write(
        proj.path().join("vaelenv.yaml"),
        "format_version: 1\npackages:\n  - neotales/ripgrep@14.1.0\n",
    )
    .unwrap();

    let plan_out = Command::new(vh_bin())
        .current_dir(proj.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .args(["--format", "json", "tool", "plan"])
        .output()
        .unwrap();
    assert!(
        plan_out.status.success(),
        "tool plan failed: {}",
        String::from_utf8_lossy(&plan_out.stderr)
    );
    let plan_json: serde_json::Value = serde_json::from_slice(&plan_out.stdout).unwrap();
    let entry = &plan_json[0];
    assert_eq!(entry["id"], "neotales/ripgrep");
    assert_eq!(entry["version"], "14.1.0");
    assert_eq!(entry["provider"], "vpkg");
    assert_eq!(entry["install_target"], "project");
    assert_eq!(entry["installed"], false);
    assert_eq!(entry["skipped"], false);
    assert!(entry["reason"].is_null(), "unexpected reason: {entry}");

    let lock_out = Command::new(vh_bin())
        .current_dir(proj.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .args(["--format", "json", "tool", "lock"])
        .output()
        .unwrap();
    assert!(
        lock_out.status.success(),
        "tool lock failed: {}",
        String::from_utf8_lossy(&lock_out.stderr)
    );
    let lock_json: serde_json::Value = serde_json::from_slice(&lock_out.stdout).unwrap();
    assert_eq!(lock_json["tools"][0]["provider"], "vpkg");

    setup_vaelget_project_db(
        vael_home.path(),
        proj.path(),
        &[VersionSetup {
            id: "neotales/ripgrep",
            version: "14.1.0",
            active: true,
            bins: &["rg"],
            env_records: vec![],
        }],
    );

    let plan_installed = Command::new(vh_bin())
        .current_dir(proj.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .args(["--format", "json", "tool", "plan"])
        .output()
        .unwrap();
    assert!(plan_installed.status.success());
    let plan_installed_json: serde_json::Value =
        serde_json::from_slice(&plan_installed.stdout).unwrap();
    assert_eq!(plan_installed_json[0]["installed"], true);

    let verify_out = Command::new(vh_bin())
        .current_dir(proj.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .args(["--format", "json", "tool", "verify"])
        .output()
        .unwrap();
    assert!(
        verify_out.status.success(),
        "tool verify failed: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );
    let verify_json: serde_json::Value = serde_json::from_slice(&verify_out.stdout).unwrap();
    assert_eq!(verify_json[0]["ok"], true);
}

#[test]
fn hook_suppresses_secrets_nv_uris_blocked_keys_and_host_secret_interpolation() {
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();

    std::fs::write(
        proj.path().join("vaelenv.yaml"),
        r#"format_version: 1
env:
  SECRET_ENTRY:
    value: "top_secret_val"
    secret: true
  GITHUB_TOKEN: "proj_token_val"
  VAULT_REF: "nv://default/api_key"
  LD_PRELOAD: "/tmp/evil.so"
  PROMPT_COMMAND: "echo pwned"
  SAFE_FALLBACK: "${GITHUB_TOKEN:-suppressed}"
  SAFE_PLAIN: "ok_val"
"#,
    )
    .unwrap();

    let out = Command::new(vh_bin())
        .current_dir(proj.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("GITHUB_TOKEN", "host_secret_value")
        .env_remove("__VH_PREV_MANAGED_ENV")
        .env_remove("__VH_PREV_TOOL_PATHS")
        .args(["shell", "activate", "bash", "--hook"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "hook failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("export SAFE_PLAIN='ok_val'"), "{stdout}");
    assert!(
        stdout.contains("export SAFE_FALLBACK='suppressed'"),
        "{stdout}"
    );
    for forbidden in [
        "SECRET_ENTRY",
        "top_secret_val",
        "GITHUB_TOKEN",
        "proj_token_val",
        "host_secret_value",
        "VAULT_REF",
        "nv://",
        "LD_PRELOAD",
        "PROMPT_COMMAND",
    ] {
        assert!(
            !stdout.contains(forbidden),
            "hook output unexpectedly contained {forbidden:?}: {stdout}"
        );
    }

    let proj_leak = tempfile::tempdir().unwrap();
    std::fs::write(
        proj_leak.path().join("vaelenv.yaml"),
        "format_version: 1\nenv:\n  LEAK_HOST_VALUE: \"${GITHUB_TOKEN}\"\n",
    )
    .unwrap();
    let leak_out = Command::new(vh_bin())
        .current_dir(proj_leak.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("GITHUB_TOKEN", "host_secret_value")
        .env_remove("__VH_PREV_MANAGED_ENV")
        .env_remove("__VH_PREV_TOOL_PATHS")
        .args(["shell", "activate", "bash", "--hook"])
        .output()
        .unwrap();
    assert!(
        leak_out.status.success(),
        "hook failed unexpectedly: {}",
        String::from_utf8_lossy(&leak_out.stderr)
    );
    let leak_stdout = String::from_utf8_lossy(&leak_out.stdout);
    assert!(
        !leak_stdout.contains("host_secret_value"),
        "hook leaked host secret into output: {leak_stdout}"
    );
    assert!(
        leak_stdout.contains("export LEAK_HOST_VALUE=''"),
        "expected empty expansion for redacted host variable: {leak_stdout}"
    );
}

#[test]
fn hook_safely_ignores_poisoned_prev_managed_env_keys() {
    let vael_home = tempfile::tempdir().unwrap();
    let vh_data = tempfile::tempdir().unwrap();
    let host_dir = tempfile::tempdir().unwrap();

    let poisoned = serde_json::json!({
        "LD_PRELOAD": "/tmp/evil.so",
        "__VH_PREV_TOOL_PATHS": "/tmp/evil/bin",
        "BAD-KEY": "should_not_crash",
        "PROMPT_COMMAND": "echo evil",
        "SAFE_RESTORE": "host_old",
    });

    let out = Command::new(vh_bin())
        .current_dir(host_dir.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("__VH_PREV_MANAGED_ENV", poisoned.to_string())
        .env_remove("__VH_PREV_TOOL_PATHS")
        .args(["shell", "activate", "bash", "--hook"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "poisoned __VH_PREV_MANAGED_ENV must not crash hook: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("export SAFE_RESTORE='host_old'"),
        "expected SAFE_RESTORE restoration: {stdout}"
    );
    for blocked in [
        "LD_PRELOAD",
        "__VH_PREV_TOOL_PATHS",
        "BAD-KEY",
        "PROMPT_COMMAND",
    ] {
        assert!(
            !stdout.contains(blocked),
            "poisoned key {blocked:?} was emitted: {stdout}"
        );
    }

    let corrupt_out = Command::new(vh_bin())
        .current_dir(host_dir.path())
        .env("VAEL_DATA_HOME", vael_home.path())
        .env("VAELHEARTH_DATA_HOME", vh_data.path())
        .env("__VH_PREV_MANAGED_ENV", "{corrupt")
        .env_remove("__VH_PREV_TOOL_PATHS")
        .args(["shell", "activate", "bash", "--hook"])
        .output()
        .unwrap();
    assert!(
        corrupt_out.status.success(),
        "malformed __VH_PREV_MANAGED_ENV must not crash hook: {}",
        String::from_utf8_lossy(&corrupt_out.stderr)
    );
    let corrupt_stdout = String::from_utf8_lossy(&corrupt_out.stdout);
    assert_eq!(
        corrupt_stdout.trim(),
        "unset __VH_PREV_MANAGED_ENV",
        "malformed prev env should emit only unset __VH_PREV_MANAGED_ENV: {corrupt_stdout}"
    );
}
