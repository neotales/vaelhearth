use std::path::Path;
use std::process::{Command, Output};

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn run_vh_env(cwd: &Path, envs: &[(&str, &Path)], args: &[&str]) -> Output {
    let mut cmd = Command::new(vh_bin());
    cmd.current_dir(cwd).args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn shell_activate_supports_five_shells_and_deactivate() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("vaelenv.yaml"),
        "format_version: 1\nenv:\n  VH_TEST_FLAG: active_val\npath:\n  - prepend: /opt/vh-custom/bin\n",
    )
    .unwrap();

    for (shell, expected_marker) in [
        ("bash", "export VH_TEST_FLAG="),
        ("zsh", "export VH_TEST_FLAG="),
        ("fish", "set -gx VH_TEST_FLAG"),
        ("powershell", "$env:VH_TEST_FLAG"),
        ("nushell", "$env.VH_TEST_FLAG"),
    ] {
        let act = run_vh_env(dir.path(), &[], &["shell", "activate", shell]);
        assert!(act.status.success(), "{shell} activate failed: {act:?}");
        let stdout = String::from_utf8_lossy(&act.stdout);
        assert!(
            stdout.contains(expected_marker),
            "missing `{expected_marker}` in {shell} output: {stdout}"
        );
        assert!(
            stdout.contains("/opt/vh-custom/bin"),
            "missing PATH prepend in {shell} output: {stdout}"
        );

        let deact = run_vh_env(
            dir.path(),
            &[],
            &["shell", "activate", shell, "--deactivate"],
        );
        assert!(
            deact.status.success(),
            "{shell} deactivate failed: {deact:?}"
        );
        let deact_out = String::from_utf8_lossy(&deact.stdout);
        assert!(
            !deact_out.is_empty(),
            "deactivate for {shell} must emit reversal commands"
        );
    }
}

#[test]
fn config_cli_supports_global_and_project_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_home = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("vaelenv.yaml"), "format_version: 1\n").unwrap();
    let envs = [("VAELHEARTH_CONFIG_HOME", cfg_home.path())];

    assert!(
        run_vh_env(
            dir.path(),
            &envs,
            &["config", "set", "--global", "ui.color", "auto"]
        )
        .status
        .success()
    );
    assert!(
        run_vh_env(
            dir.path(),
            &envs,
            &["config", "set", "--local", "context", "staging"]
        )
        .status
        .success()
    );

    let g_get = run_vh_env(
        dir.path(),
        &envs,
        &["config", "get", "--global", "ui.color"],
    );
    assert!(g_get.status.success());
    assert_eq!(String::from_utf8_lossy(&g_get.stdout).trim(), "auto");

    let p_get = run_vh_env(dir.path(), &envs, &["config", "get", "--local", "context"]);
    assert!(p_get.status.success());
    assert_eq!(String::from_utf8_lossy(&p_get.stdout).trim(), "staging");

    let list = run_vh_env(
        dir.path(),
        &envs,
        &["--format", "json", "config", "list", "--global"],
    );
    assert!(list.status.success());
    let list_json: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(list_json["ui.color"], "auto");

    assert!(
        run_vh_env(
            dir.path(),
            &envs,
            &["config", "unset", "--global", "ui.color"]
        )
        .status
        .success()
    );
    assert!(
        !run_vh_env(
            dir.path(),
            &envs,
            &["config", "get", "--global", "ui.color"]
        )
        .status
        .success()
    );
}

#[test]
fn workspace_list_expands_globs_and_respects_excludes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("packages/api")).unwrap();
    std::fs::create_dir_all(dir.path().join("packages/web")).unwrap();
    std::fs::create_dir_all(dir.path().join("packages/ignored")).unwrap();

    std::fs::write(
        dir.path().join("vaelenv.yaml"),
        "format_version: 1\nworkspace:\n  members:\n    - \"packages/*\"\n  exclude:\n    - \"packages/ignored\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("packages/api/vaelenv.yaml"),
        "format_version: 1\ntasks:\n  serve:\n    use: exec\n    run: \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("packages/web/vaelenv.yaml"),
        "format_version: 1\njobs:\n  build:\n    steps:\n      - \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("packages/ignored/vaelenv.yaml"),
        "format_version: 1\n",
    )
    .unwrap();

    let out = run_vh_env(dir.path(), &[], &["--format", "json", "workspace", "list"]);
    assert!(out.status.success(), "workspace list failed: {out:?}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["schema_version"], 1);
    let members = json["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    let names: Vec<&str> = members
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["api", "web"]);
}

#[test]
fn export_formats_and_ts_eval_cache_invalidation_work() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let envs = [("VAELHEARTH_CACHE_HOME", cache.path())];

    std::fs::write(dir.path().join("helper.ts"), "export const val = \"v1\";\n").unwrap();
    std::fs::write(
        dir.path().join(".vaelenv.ts"),
        "import { defineConfig } from \"vael:hearth\";\nimport { val } from \"./helper.ts\";\nexport default defineConfig({\n  env: { VER: val },\n  tasks: { hello: { use: \"exec\", run: \"true\" } },\n});\n",
    )
    .unwrap();

    let i1 = run_vh_env(dir.path(), &envs, &["--format", "json", "inspect"]);
    assert!(i1.status.success(), "inspect 1 failed: {i1:?}");
    let j1: serde_json::Value = serde_json::from_slice(&i1.stdout).unwrap();
    assert!(
        j1["environment"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"] == "VER" && e["value"] == "v1")
    );

    let st1: serde_json::Value = serde_json::from_slice(
        &run_vh_env(dir.path(), &envs, &["--format", "json", "cache", "status"]).stdout,
    )
    .unwrap();
    assert_eq!(st1["entries"], 1);

    // Edit imported TS module -> cache invalidates automatically.
    std::fs::write(dir.path().join("helper.ts"), "export const val = \"v2\";\n").unwrap();
    let i2 = run_vh_env(dir.path(), &envs, &["--format", "json", "inspect"]);
    assert!(i2.status.success());
    let j2: serde_json::Value = serde_json::from_slice(&i2.stdout).unwrap();
    assert!(
        j2["environment"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"] == "VER" && e["value"] == "v2")
    );

    for (kind, needle) in [
        ("yaml", "VER: v2"),
        ("json", "\"VER\": \"v2\""),
        ("toml", "VER = "),
        ("dotenv", "VER="),
    ] {
        let exp = run_vh_env(dir.path(), &envs, &["export", "--kind", kind]);
        assert!(exp.status.success(), "export {kind} failed: {exp:?}");
        let stdout = String::from_utf8_lossy(&exp.stdout);
        assert!(
            stdout.contains(needle) && stdout.contains("v2"),
            "export {kind} missing `{needle}` / `v2` in:\n{stdout}"
        );
    }

    let exported_file = dir.path().join("out.yaml");
    let exp_out = run_vh_env(
        dir.path(),
        &envs,
        &[
            "export",
            "--kind",
            "yaml",
            "--out",
            exported_file.to_str().unwrap(),
        ],
    );
    assert!(exp_out.status.success());
    assert!(
        std::fs::read_to_string(&exported_file)
            .unwrap()
            .contains("VER: v2")
    );

    let cleared: serde_json::Value = serde_json::from_slice(
        &run_vh_env(dir.path(), &envs, &["--format", "json", "cache", "clear"]).stdout,
    )
    .unwrap();
    assert!(cleared["removed"].as_u64().unwrap() >= 1);
    let st2: serde_json::Value = serde_json::from_slice(
        &run_vh_env(dir.path(), &envs, &["--format", "json", "cache", "status"]).stdout,
    )
    .unwrap();
    assert_eq!(st2["entries"], 0);
}
