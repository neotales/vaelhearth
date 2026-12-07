use std::process::Command;

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn vhearth_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vhearth")
}

#[test]
fn cli_runs_yaml_tasks_jobs_dotenv_and_inline_vaeljs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".env"),
        "GREETING=hello\nAPI_TOKEN=supersecret123\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("vaelenv.yaml"),
        r#"
format_version: 1
env:
  APP_ENV: dev
  BANNER: ${GREETING}-vaelhearth
dotenv:
  - .env
tasks:
  prep:
    use: vaeljs
    run: |
      import { writeTextFile } from "vael:fs";
      import { render } from "vael:template";
      import { client, connectSync } from "vael:ssh";
      if (typeof client !== "function" || typeof connectSync !== "function") {
        throw new Error("missing vael:ssh");
      }
      const text = render("{{ .word | upper }}", { word: "ready" });
      writeTextFile("prep.txt", text);
  build:
    needs: [prep]
    use: exec
    run: "true"
jobs:
  ci:
    steps:
      - build
      - name: finish
        use: vaeljs
        run: |
          import { readTextFile, writeTextFile } from "vael:fs";
          import { env } from "vael:hearth";
          const prep = readTextFile("prep.txt");
          writeTextFile("done.txt", `${prep}:${env.get("BANNER")}`);
"#,
    )
    .unwrap();

    // Validate JSON output
    let val = Command::new(vh_bin())
        .current_dir(dir.path())
        .args(["validate", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        val.status.success(),
        "{}",
        String::from_utf8_lossy(&val.stderr)
    );
    let val_json: serde_json::Value = serde_json::from_slice(&val.stdout).unwrap();
    assert_eq!(val_json["valid"], true);
    assert_eq!(val_json["schema_version"], 1);

    // Inspect JSON output verifies redaction of API_TOKEN
    let insp = Command::new(vhearth_bin())
        .current_dir(dir.path())
        .args(["inspect", "--format", "json"])
        .output()
        .unwrap();
    assert!(insp.status.success());
    let insp_str = String::from_utf8_lossy(&insp.stdout);
    assert!(
        !insp_str.contains("supersecret123"),
        "secret leaked in inspect: {insp_str}"
    );
    let insp_json: serde_json::Value = serde_json::from_str(&insp_str).unwrap();
    let token_entry = insp_json["environment"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == "API_TOKEN")
        .unwrap();
    assert_eq!(token_entry["secret"], true);
    assert_eq!(token_entry["value"], "[REDACTED]");

    // Run job end-to-end
    let run = Command::new(vh_bin())
        .current_dir(dir.path())
        .args(["job", "run", "ci", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let done = std::fs::read_to_string(dir.path().join("done.txt")).unwrap();
    assert_eq!(done, "READY:hello-vaelhearth");
}

#[test]
fn cli_runs_ts_entrypoint_and_vaelenv_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".vaelenv.ts"),
        r#"
import { defineConfig, env } from "vael:hearth";
import { writeTextFile } from "vael:fs";

export default defineConfig({
  env: { MODE: "ts" },
  tasks: {
    write: {
      run() {
        writeTextFile("ts-out.txt", `mode=${env.get("MODE")}`);
      },
    },
  },
});
"#,
    )
    .unwrap();

    let res = Command::new(vh_bin())
        .current_dir(dir.path())
        .args(["run", "write", "-e", "MODE=override"])
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    let out = std::fs::read_to_string(dir.path().join("ts-out.txt")).unwrap();
    assert_eq!(out, "mode=override");

    let dot_dir = tempfile::tempdir().unwrap();
    std::fs::write(dot_dir.path().join(".vaelenv"), "PLAIN_KEY=plain_val\n").unwrap();
    let dot_insp = Command::new(vh_bin())
        .current_dir(dot_dir.path())
        .args(["inspect", "--format", "json"])
        .output()
        .unwrap();
    assert!(dot_insp.status.success());
    let json: serde_json::Value = serde_json::from_slice(&dot_insp.stdout).unwrap();
    assert!(
        json["environment"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"] == "PLAIN_KEY" && e["value"] == "plain_val")
    );
}
