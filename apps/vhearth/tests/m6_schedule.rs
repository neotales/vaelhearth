use std::path::Path;
use std::process::{Command, Output};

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

#[test]
fn schedule_list_validate_next_run_export_and_vael_cron() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("vaelenv.yaml"),
        r#"
format_version: 1
tasks:
  tick:
    schedule: "*/10 * * * *"
    use: vaeljs
    run: |
      import { validate, next, schedules } from "vael:cron";
      import { writeTextFile } from "vael:fs";
      const v = validate("*/5 * * * *");
      const runs = next("@daily", 2, 0);
      const list = schedules();
      writeTextFile("cron.json", JSON.stringify({ v, runs, list }));
jobs:
  nightly:
    schedule:
      cron: "@daily"
      enabled: true
    steps:
      - tick
"#,
    )
    .unwrap();

    let list = run_vh(dir.path(), &["--format", "json", "schedule", "list"]);
    assert!(list.status.success(), "schedule list failed: {list:?}");
    let list_json: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(list_json["schema_version"], 1);
    assert_eq!(list_json["schedules"].as_array().unwrap().len(), 2);

    assert!(
        run_vh(dir.path(), &["schedule", "validate"])
            .status
            .success()
    );

    let next_out = run_vh(
        dir.path(),
        &[
            "--format", "json", "schedule", "next", "nightly", "--count", "3",
        ],
    );
    assert!(next_out.status.success());
    let next_json: serde_json::Value = serde_json::from_slice(&next_out.stdout).unwrap();
    assert_eq!(next_json["runs"].as_array().unwrap().len(), 3);

    let run_once = run_vh(
        dir.path(),
        &["--format", "json", "schedule", "run", "tick", "--once"],
    );
    assert!(
        run_once.status.success(),
        "schedule run failed: {run_once:?}"
    );
    let cron_out: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("cron.json")).unwrap())
            .unwrap();
    assert_eq!(cron_out["v"]["valid"], true);
    assert_eq!(cron_out["runs"][0]["utc"], "1970-01-02T00:00:00Z");
    assert_eq!(cron_out["list"].as_array().unwrap().len(), 2);

    for target in ["systemd", "cron", "launchd", "taskscheduler"] {
        let exp = run_vh(dir.path(), &["schedule", "export", "--target", target]);
        assert!(exp.status.success(), "export {target} failed: {exp:?}");
        let stdout = String::from_utf8_lossy(&exp.stdout);
        assert!(stdout.contains("nightly") && stdout.contains("tick"));
    }

    // Invalid cron is rejected during `vh validate` AND `vh schedule validate`.
    std::fs::write(
        dir.path().join("vaelenv.yaml"),
        "format_version: 1\ntasks:\n  bad:\n    schedule: \"invalid cron\"\n    use: exec\n    run: \"true\"\n",
    )
    .unwrap();
    assert!(!run_vh(dir.path(), &["validate"]).status.success());
    assert!(
        !run_vh(dir.path(), &["schedule", "validate"])
            .status
            .success()
    );
}
