use std::path::Path;
use std::process::Command;

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn write_sample_project(root: &Path) {
    let key = neotales_age::AgeKey::generate().unwrap();
    std::fs::write(root.join("key.txt"), format!("{}\n", key.private_key())).unwrap();
    std::fs::write(
        root.join("vaelenv.yaml"),
        r#"
format_version: 1
dotenv:
  - path: .env.staging
    contexts: [staging]
    required: false
  - path: .env.prod
    contexts: [prod]
    required: false
tools:
  - id: ripgrep
    version: "14.1.0"
vaults:
  - name: app
    driver: age-json
    path: vaults/app.json
    identity: key.txt
tasks:
  _base:
    template: true
    parameters:
      - name: env
        type: string
        required: true
        short: e
        selection: [dev, staging, prod]
        description: Target environment
  deploy:
    extends: _base
    desc: Deploy service
    parameters:
      - name: dry_run
        type: bool
        default: "false"
        description: Preview changes
      - name: replicas
        type: int
        default: "2"
        description: Instance count
    use: vaeljs
    run: |
      import { getInput, setOutput } from "vael:tasks";
      setOutput("summary", `${getInput("env")}:${getInput("dry_run")}:${getInput("replicas")}`);
  lint:
    desc: Run linter
    use: portable
    run: "echo lint-ok"
jobs:
  release:
    desc: Full release pipeline
    steps:
      - lint
      - deploy
"#,
    )
    .unwrap();
}

fn run_complete(dir: &Path, shell: &str, cword: usize, words: &[&str]) -> Vec<String> {
    let mut cmd = Command::new(vh_bin());
    cmd.current_dir(dir)
        .args([
            "__complete",
            "--shell",
            shell,
            "--cword",
            &cword.to_string(),
            "--",
        ])
        .args(words);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "__complete failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "__complete must never pollute stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn completion_scripts_support_all_seven_shells_and_validate_posix_syntax() {
    for shell in ["bash", "sh", "zsh", "fish", "pwsh", "powershell", "nushell"] {
        let out = Command::new(vh_bin())
            .args(["completion", shell])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "vh completion {shell} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let script = String::from_utf8_lossy(&out.stdout);
        assert!(
            script.contains("vh") && script.contains("vhearth"),
            "missing vh/vhearth registration for {shell}:\n{script}"
        );
        assert!(
            script.contains("__complete") || shell == "sh",
            "missing dynamic completer hook in {shell}"
        );

        #[cfg(unix)]
        if matches!(shell, "bash" | "sh") {
            let tmp = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(tmp.path(), script.as_bytes()).unwrap();
            let syntax = Command::new(shell)
                .args(["-n"])
                .arg(tmp.path())
                .output()
                .unwrap();
            assert!(
                syntax.status.success(),
                "{shell} -n failed on generated completion script:\n{}",
                String::from_utf8_lossy(&syntax.stderr)
            );
        }
    }
}

#[allow(clippy::too_many_lines)]
#[test]
fn dynamic_completion_suggests_tasks_jobs_and_task_inputs() {
    let dir = tempfile::tempdir().unwrap();
    write_sample_project(dir.path());

    let val = Command::new(vh_bin())
        .current_dir(dir.path())
        .arg("validate")
        .output()
        .unwrap();
    assert!(
        val.status.success(),
        "sample project validate failed: {}",
        String::from_utf8_lossy(&val.stderr)
    );

    // 1. Top-level completes subcommands + non-template tasks (excludes template `_base`).
    let top = run_complete(dir.path(), "zsh", 1, &["vh", ""]);
    assert!(
        top.iter().any(|l| l.starts_with("deploy\tDeploy service")),
        "missing deploy in top: {top:?}"
    );
    assert!(top.iter().any(|l| l.starts_with("lint\tRun linter")));
    assert!(top.iter().any(|l| l.starts_with("run\t")));
    assert!(!top.iter().any(|l| l.starts_with("_base")));

    // 2. Task name positions: `vh run <TAB>` and `vh task plan <TAB>`.
    let run_tasks = run_complete(dir.path(), "fish", 2, &["vh", "run", "d"]);
    assert_eq!(run_tasks, vec!["deploy\tDeploy service"]);
    let plan_tasks = run_complete(dir.path(), "pwsh", 3, &["vh", "task", "plan", ""]);
    assert!(plan_tasks.iter().any(|l| l.starts_with("deploy\t")));
    assert!(plan_tasks.iter().any(|l| l.starts_with("lint\t")));

    // 3. Job name positions: `vh job run <TAB>`.
    let jobs = run_complete(dir.path(), "nushell", 3, &["vhearth", "job", "run", "rel"]);
    assert_eq!(jobs, vec!["release\tFull release pipeline"]);

    // 4. Task inputs via `-i <TAB>`, deduping already supplied `-i env=prod`.
    let inputs = run_complete(
        dir.path(),
        "zsh",
        6,
        &["vh", "run", "deploy", "-i", "env=prod", "-i", ""],
    );
    assert!(!inputs.iter().any(|l| l.starts_with("env=")));
    assert!(
        inputs
            .iter()
            .any(|l| l.starts_with("dry_run=\t(bool, optional, default=false) Preview changes"))
    );
    assert!(
        inputs
            .iter()
            .any(|l| l.starts_with("replicas=\t(int, optional, default=2) Instance count"))
    );

    // 5. Bool & default input value completion after `=`, including Bash `COMP_WORDBREAKS` split.
    let bash_eq = run_complete(
        dir.path(),
        "bash",
        6,
        &["vh", "run", "deploy", "-i", "dry_run", "=", ""],
    );
    assert_eq!(bash_eq, vec!["true", "false"]);

    // 6. `--input=<partial>` inline form, shorthand `vh <task> -i <TAB>`, and `job run`.
    let inline = run_complete(dir.path(), "zsh", 3, &["vh", "run", "deploy", "--input=d"]);
    assert!(inline.iter().any(|l| l.starts_with("--input=dry_run=")));

    let shorthand = run_complete(dir.path(), "pwsh", 3, &["vh", "deploy", "-i", "e"]);
    assert!(shorthand.iter().any(|l| l.starts_with("env=")));

    let job_inputs = run_complete(
        dir.path(),
        "fish",
        5,
        &["vh", "job", "run", "release", "-i", "e"],
    );
    assert!(job_inputs.iter().any(|l| l.starts_with("env=")));

    // 7. Context, vault, tool, and shell flag completions.
    let ctxs = run_complete(dir.path(), "bash", 2, &["vh", "-c", ""]);
    assert_eq!(ctxs, vec!["default", "prod", "staging"]);
    let shells = run_complete(dir.path(), "bash", 2, &["vh", "completion", "p"]);
    assert_eq!(shells, vec!["pwsh", "powershell"]);
    let vaults = run_complete(dir.path(), "bash", 3, &["vh", "vault", "keys", ""]);
    assert_eq!(vaults, vec!["app"]);
    let tools = run_complete(dir.path(), "bash", 3, &["vh", "tool", "where", ""]);
    assert_eq!(tools, vec!["ripgrep"]);

    // 8. Shorthand task run with direct flags & `-i` fallback works end-to-end.
    let direct_run = Command::new(vh_bin())
        .current_dir(dir.path())
        .args([
            "deploy",
            "--env",
            "prod",
            "--dry-run",
            "--replicas",
            "4",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        direct_run.status.success(),
        "direct flag shorthand run failed: {}",
        String::from_utf8_lossy(&direct_run.stderr)
    );
    let direct_json: serde_json::Value = serde_json::from_slice(&direct_run.stdout).unwrap();
    assert_eq!(direct_json["tasks"][0]["outputs"]["summary"], "prod:true:4");

    // 9. Dynamic completion suggests direct task/job flags, `--no-*`, choices, and Bash `--flag=` values.
    let direct_flags = run_complete(dir.path(), "zsh", 2, &["vh", "deploy", "--"]);
    assert!(direct_flags.iter().any(|l| l.starts_with("--env\t")));
    assert!(direct_flags.iter().any(|l| l.starts_with("--dry-run\t")));
    assert!(direct_flags.iter().any(|l| l.starts_with("--no-dry-run\t")));
    assert!(direct_flags.iter().any(|l| l.starts_with("--replicas\t")));

    let bare_after_task = run_complete(dir.path(), "zsh", 2, &["vh", "deploy", ""]);
    assert!(bare_after_task.iter().any(|l| l.starts_with("--env\t")));

    let short_flags = run_complete(dir.path(), "zsh", 2, &["vh", "deploy", "-"]);
    assert!(short_flags.iter().any(|l| l.starts_with("-e\t")));

    let choice_vals = run_complete(dir.path(), "fish", 3, &["vh", "deploy", "--env", ""]);
    assert_eq!(
        choice_vals,
        vec![
            "dev\tTarget environment",
            "staging\tTarget environment",
            "prod\tTarget environment",
        ]
    );

    let bash_flag_eq = run_complete(dir.path(), "bash", 4, &["vh", "deploy", "--env", "=", ""]);
    assert_eq!(bash_flag_eq, vec!["dev", "staging", "prod"]);

    let deduped_flags = run_complete(
        dir.path(),
        "zsh",
        5,
        &["vh", "deploy", "--env", "prod", "--no-dry-run", "--"],
    );
    assert!(!deduped_flags.iter().any(|l| l.starts_with("--env\t")));
    assert!(!deduped_flags.iter().any(|l| l.starts_with("--dry-run\t")));
    assert!(deduped_flags.iter().any(|l| l.starts_with("--replicas\t")));

    let job_direct_flags = run_complete(
        dir.path(),
        "pwsh",
        4,
        &["vh", "job", "run", "release", "--"],
    );
    assert!(job_direct_flags.iter().any(|l| l.starts_with("--env\t")));
    assert!(
        job_direct_flags
            .iter()
            .any(|l| l.starts_with("--dry-run\t"))
    );

    // 10. Outside a project directory, completion silently falls back to CLI commands.
    let empty_dir = tempfile::tempdir().unwrap();
    let fallback = run_complete(empty_dir.path(), "bash", 1, &["vh", ""]);
    assert!(fallback.iter().any(|l| l == "run"));
    assert!(fallback.iter().any(|l| l == "completion"));
}
