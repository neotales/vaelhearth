use std::path::Path;
use std::process::{Command, Output};

use neotales_age::AgeKey;

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn run_vh(cwd: &Path, args: &[&str]) -> Output {
    Command::new(vh_bin())
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap()
}

fn write_vault_project(dir: &Path, key: &AgeKey) {
    std::fs::write(dir.join("key.txt"), format!("{}\n", key.private_key())).unwrap();
    let manifest = format!(
        r#"
format_version: 1
vaults:
  - name: dev
    driver: age-json
    path: vaults/dev.json
    identity: key.txt
  - name: db
    driver: age-sqlite
    path: vaults/db.sqlite
    identity: "{priv_key}"
    recipient: "{pub_key}"
env:
  DB_PASS: "nv://db/DB_PASS"
  API_KEY: "nv://dev/secrets/API_KEY"
tasks:
  use_vaults:
    use: vaeljs
    run: |
      import {{ vaults, set, get, getMany, list }} from "vael:vaults";
      import {{ env }} from "vael:hearth";
      import {{ writeTextFile }} from "vael:fs";
      set("nv://dev/SCRIPT_SECRET", "script-secret-xyz");
      const allVaults = vaults();
      const gotOne = get("nv://db/DB_PASS");
      const many = getMany(["nv://dev/API_KEY", "nv://dev/SCRIPT_SECRET"]);
      const keys = list("dev");
      console.log(`leaked=${{gotOne}} resolved=${{env.get("API_KEY")}}`);
      writeTextFile("result.json", JSON.stringify({{
        allVaults,
        gotOne,
        many,
        keys,
        envDbPass: env.get("DB_PASS"),
      }}));
"#,
        priv_key = key.private_key(),
        pub_key = key.public_key(),
    );
    std::fs::write(dir.join("vaelenv.yaml"), manifest).unwrap();
}

#[test]
fn cli_vault_crud_masking_and_reveal_across_age_backends() {
    let dir = tempfile::tempdir().unwrap();
    let key = AgeKey::generate().unwrap();
    write_vault_project(dir.path(), &key);

    assert!(
        run_vh(
            dir.path(),
            &["vault", "set", "dev", "API_KEY", "secret-dev-123"]
        )
        .status
        .success()
    );
    assert!(
        run_vh(
            dir.path(),
            &["vault", "set", "db", "DB_PASS", "secret-db-456"]
        )
        .status
        .success()
    );

    let list = run_vh(dir.path(), &["--format", "json", "vault", "list"]);
    assert!(list.status.success());
    let list_json: Vec<serde_json::Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(list_json.len(), 2);

    let status = run_vh(dir.path(), &["--format", "json", "vault", "status"]);
    assert!(status.status.success(), "status failed: {status:?}");
    let status_json: Vec<serde_json::Value> = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status_json[0]["ready"], true);
    assert_eq!(status_json[0]["key_count"], 1);
    assert_eq!(status_json[1]["ready"], true);
    assert_eq!(status_json[1]["key_count"], 1);

    let keys = run_vh(dir.path(), &["--format", "json", "vault", "keys", "dev"]);
    assert!(keys.status.success());
    let keys_json: Vec<String> = serde_json::from_slice(&keys.stdout).unwrap();
    assert_eq!(keys_json, vec!["API_KEY"]);

    let masked = run_vh(dir.path(), &["vault", "get", "dev", "API_KEY"]);
    assert!(masked.status.success());
    assert_eq!(String::from_utf8_lossy(&masked.stdout).trim(), "[REDACTED]");

    let revealed = run_vh(dir.path(), &["vault", "get", "dev", "API_KEY", "--reveal"]);
    assert!(revealed.status.success());
    assert_eq!(
        String::from_utf8_lossy(&revealed.stdout).trim(),
        "secret-dev-123"
    );

    assert!(
        run_vh(dir.path(), &["vault", "remove", "dev", "API_KEY"])
            .status
            .success()
    );
    let after_rm = run_vh(dir.path(), &["vault", "get", "dev", "API_KEY", "--reveal"]);
    assert!(!after_rm.status.success());
}

#[test]
fn nv_uri_resolution_exec_inspect_redaction_and_vael_vaults_module() {
    let dir = tempfile::tempdir().unwrap();
    let key = AgeKey::generate().unwrap();
    write_vault_project(dir.path(), &key);

    assert!(
        run_vh(
            dir.path(),
            &["vault", "set", "dev", "API_KEY", "dev-tok-888"]
        )
        .status
        .success()
    );
    assert!(
        run_vh(
            dir.path(),
            &["vault", "set", "db", "DB_PASS", "db-pass-999"]
        )
        .status
        .success()
    );

    // `vh inspect` must redact resolved nv:// secrets
    let inspect = run_vh(dir.path(), &["--format", "json", "inspect"]);
    assert!(inspect.status.success(), "inspect failed: {inspect:?}");
    let inspect_stdout = String::from_utf8_lossy(&inspect.stdout);
    assert!(!inspect_stdout.contains("dev-tok-888"));
    assert!(!inspect_stdout.contains("db-pass-999"));
    assert!(inspect_stdout.contains("[REDACTED]"));

    // `vh exec` injects real resolved secrets into child environment
    let exec_out = run_vh(
        dir.path(),
        &[
            "exec",
            "--",
            "sh",
            "-c",
            "printf '%s:%s' \"$API_KEY\" \"$DB_PASS\"",
        ],
    );
    assert!(exec_out.status.success(), "exec failed: {exec_out:?}");
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout),
        "dev-tok-888:db-pass-999"
    );

    // `vael:vaults` inside `use: vaeljs` reads/writes secrets and redacts console output
    let task_out = run_vh(dir.path(), &["run", "use_vaults"]);
    assert!(task_out.status.success(), "use_vaults failed: {task_out:?}");
    let stdout = String::from_utf8_lossy(&task_out.stdout);
    assert!(stdout.contains("leaked=[REDACTED]"));
    assert!(stdout.contains("resolved=[REDACTED]"));
    assert!(!stdout.contains("db-pass-999"));
    assert!(!stdout.contains("dev-tok-888"));

    let result: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("result.json")).unwrap())
            .unwrap();
    assert_eq!(result["gotOne"], "db-pass-999");
    assert_eq!(result["envDbPass"], "db-pass-999");
    assert_eq!(result["many"]["nv://dev/API_KEY"], "dev-tok-888");
    assert_eq!(
        result["many"]["nv://dev/SCRIPT_SECRET"],
        "script-secret-xyz"
    );
}
