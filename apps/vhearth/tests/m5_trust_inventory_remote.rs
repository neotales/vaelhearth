use std::path::Path;
use std::process::{Command, Output};

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn run_vh(cwd: &Path, state: &Path, cache: &Path, args: &[&str]) -> Output {
    Command::new(vh_bin())
        .current_dir(cwd)
        .env("VAELHEARTH_STATE_HOME", state)
        .env("VAELHEARTH_CACHE_HOME", cache)
        .args(args)
        .output()
        .unwrap()
}

fn init_bare_git_repo_with_commit(dir: &Path) -> (String, String) {
    let work = dir.join("remote-src");
    std::fs::create_dir_all(&work).unwrap();
    let run_git = |cwd: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    run_git(&work, &["init", "--quiet"]);
    run_git(&work, &["config", "user.email", "test@vaelhearth.local"]);
    run_git(&work, &["config", "user.name", "Test"]);
    std::fs::write(
        work.join("mod.ts"),
        "export const remoteTag = 'pinned-ok';\n",
    )
    .unwrap();
    run_git(&work, &["add", "."]);
    run_git(&work, &["commit", "-m", "initial", "--quiet"]);
    let sha = run_git(&work, &["rev-parse", "HEAD"]);
    let url = if cfg!(windows) {
        format!("file:///{}", work.to_string_lossy().replace('\\', "/"))
    } else {
        format!("file://{}", work.display())
    };
    (url, sha)
}

fn write_inventory_manifest(dir: &Path) {
    std::fs::write(
        dir.join("vaelenv.yaml"),
        r#"
format_version: 1
inventory:
  hosts:
    alpha:
      host: 127.0.0.1
      port: 2222
      username: dev
      groups: [web]
      tags: [blue]
    beta:
      host: 127.0.0.1
      port: 2223
      username: ops
      groups: [db]
      tags: [green]
tasks:
  inv_check:
    use: vaeljs
    run: |
      import { hosts, host, groups } from "vael:inventory";
      import { writeTextFile } from "vael:fs";
      writeTextFile("inv.json", JSON.stringify({
        all: hosts().map(h => h.name),
        web: hosts("web").map(h => h.name),
        blue: hosts("@blue").map(h => h.name),
        alphaHost: host("alpha").host,
        groups: groups(),
      }));
  try_ssh:
    use: vaeljs
    run: |
      import { connect } from "vael:inventory";
      connect("beta");
"#,
    )
    .unwrap();
}

#[test]
fn trust_store_vh502_vh503_and_inventory_queries_work() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    write_inventory_manifest(dir.path());

    // Inventory list filtering
    let inv = run_vh(
        dir.path(),
        state.path(),
        cache.path(),
        &["--format", "json", "inventory", "list", "--tag", "blue"],
    );
    assert!(inv.status.success(), "inventory list failed: {inv:?}");
    let inv_json: serde_json::Value = serde_json::from_slice(&inv.stdout).unwrap();
    assert_eq!(inv_json["schema_version"], 1);
    assert_eq!(inv_json["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(inv_json["hosts"][0]["name"], "alpha");

    // Strict mode before any grant -> VH502
    let deny_first = run_vh(
        dir.path(),
        state.path(),
        cache.path(),
        &["--strict-trust", "run", "try_ssh"],
    );
    assert!(!deny_first.status.success());
    let stderr_first = String::from_utf8_lossy(&deny_first.stderr);
    assert!(
        stderr_first.contains("VH502"),
        "expected VH502 for ungranted inventory, got: {stderr_first}"
    );

    // Grant alpha -> strict query task succeeds; beta still denied with VH503 (newly added/ungranted)
    assert!(
        run_vh(
            dir.path(),
            state.path(),
            cache.path(),
            &["trust", "add", "--host", "alpha"],
        )
        .status
        .success()
    );
    let deny_second = run_vh(
        dir.path(),
        state.path(),
        cache.path(),
        &["--strict-trust", "run", "try_ssh"],
    );
    assert!(!deny_second.status.success());
    let stderr_second = String::from_utf8_lossy(&deny_second.stderr);
    assert!(
        stderr_second.contains("VH503"),
        "expected VH503 for ungranted beta when alpha is granted, got: {stderr_second}"
    );

    // Non-strict invocation of inv_check
    let check = run_vh(
        dir.path(),
        state.path(),
        cache.path(),
        &["run", "inv_check"],
    );
    assert!(check.status.success(), "inv_check failed: {check:?}");
    let out: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("inv.json")).unwrap())
            .unwrap();
    assert_eq!(out["web"], serde_json::json!(["alpha"]));
    assert_eq!(out["blue"], serde_json::json!(["alpha"]));

    let st: serde_json::Value = serde_json::from_slice(
        &run_vh(
            dir.path(),
            state.path(),
            cache.path(),
            &["--strict-trust", "--format", "json", "trust", "status"],
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(st["schema_version"], 1);
    assert_eq!(st["ssh_hosts"], serde_json::json!(["alpha"]));
}

#[test]
fn remote_module_cache_fetches_pinned_commit_and_rejects_unpinned() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (repo_url, sha) = init_bare_git_repo_with_commit(dir.path());

    let manifest = format!(
        r#"
format_version: 1
remotes:
  - name: shared-lib
    url: "{repo_url}"
    commit: "{sha}"
"#
    );
    std::fs::write(dir.path().join("vaelenv.yaml"), manifest).unwrap();

    let insp1 = run_vh(
        dir.path(),
        state.path(),
        cache.path(),
        &["--format", "json", "remote", "inspect"],
    );
    assert!(insp1.status.success());
    let j1: Vec<serde_json::Value> = serde_json::from_slice(&insp1.stdout).unwrap();
    assert_eq!(j1[0]["valid_pin"], true);
    assert_eq!(j1[0]["cached"], false);

    let fetched = run_vh(
        dir.path(),
        state.path(),
        cache.path(),
        &["--format", "json", "remote", "fetch"],
    );
    assert!(fetched.status.success(), "remote fetch failed: {fetched:?}");
    let receipts: Vec<serde_json::Value> = serde_json::from_slice(&fetched.stdout).unwrap();
    let checkout = std::path::PathBuf::from(receipts[0]["checkout_dir"].as_str().unwrap());
    assert!(checkout.join("mod.ts").is_file());

    // Unpinned branch ref must be rejected
    std::fs::write(
        dir.path().join("vaelenv.yaml"),
        format!("format_version: 1\nremotes:\n  - name: bad\n    url: \"{repo_url}\"\n    commit: \"main\"\n"),
    )
    .unwrap();
    assert!(
        !run_vh(dir.path(), state.path(), cache.path(), &["remote", "fetch"])
            .status
            .success()
    );

    assert!(
        run_vh(dir.path(), state.path(), cache.path(), &["remote", "clear"])
            .status
            .success()
    );
}
