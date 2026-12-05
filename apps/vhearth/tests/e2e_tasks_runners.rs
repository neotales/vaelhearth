use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn pwsh_is_runnable(bin: &Path) -> bool {
    Command::new(bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn resolve_pwsh_path_env() -> Option<String> {
    if pwsh_is_runnable(Path::new("pwsh")) {
        return std::env::var("PATH").ok();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let installs = home.join(".local/share/mise/installs/powershell");
    let entries = std::fs::read_dir(installs).ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        let bin = if cfg!(windows) {
            dir.join("pwsh.exe")
        } else {
            dir.join("pwsh")
        };
        if bin.is_file() && pwsh_is_runnable(&bin) {
            let mut paths = vec![dir];
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            return std::env::join_paths(paths)
                .ok()
                .and_then(|s| s.into_string().ok());
        }
    }
    None
}

fn run_vh(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let xdg = dir.join(".xdg");
    let config_dir = xdg.join("config");
    let data_dir = xdg.join("data");
    let cache_dir = xdg.join("cache");
    let state_dir = xdg.join("state");
    for p in [&config_dir, &data_dir, &cache_dir, &state_dir] {
        std::fs::create_dir_all(p).unwrap();
    }

    let mut cmd = Command::new(vh_bin());
    cmd.current_dir(dir)
        .args(args)
        .env("VAELHEARTH_CONFIG_HOME", &config_dir)
        .env("VAELHEARTH_DATA_HOME", &data_dir)
        .env("VAELHEARTH_CACHE_HOME", &cache_dir)
        .env("VAELHEARTH_STATE_HOME", &state_dir);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn assert_ok(out: &Output, label: &str) {
    assert!(
        out.status.success(),
        "{label} failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn e2e_multi_runner_tasks_including_pwsh() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("pwsh-work")).unwrap();

    std::fs::write(
        root.join("vaelenv.yaml"),
        r#"
format_version: 1
env:
  SHARED_TOKEN: runner-ok
  VH_PWSH_ENV: pwsh-env-ok
tasks:
  t_bash:
    use: bash
    run: |
      set -euo pipefail
      echo "bash:$SHARED_TOKEN" > bash.out
  t_sh:
    needs: [t_bash]
    use: sh
    run: |
      echo "sh:$SHARED_TOKEN" > sh.out
  t_python:
    needs: [t_sh]
    use: python
    run: |
      import os
      with open("python.out", "w") as f:
          f.write(f"py:{os.environ['SHARED_TOKEN']}\n")
  t_portable:
    needs: [t_python]
    use: portable
    run: "echo portable:$SHARED_TOKEN > portable.out"
  t_exec:
    needs: [t_portable]
    use: exec
    run: "touch"
    args: ["exec.out"]
  t_js:
    needs: [t_exec]
    use: vaeljs
    run: |
      import { readTextFile, writeTextFile } from "vael:fs";
      const summary = [
        readTextFile("bash.out").trim(),
        readTextFile("sh.out").trim(),
        readTextFile("python.out").trim(),
        readTextFile("portable.out").trim(),
      ].join("|");
      writeTextFile("js.out", summary);
  t_pwsh:
    use: pwsh
    cwd: pwsh-work
    run: |
      $ErrorActionPreference = 'Stop'
      $payload = @{
        edition = $PSVersionTable.PSEdition
        env_val = $env:VH_PWSH_ENV
        cwd = (Get-Location).Path
      } | ConvertTo-Json -Compress
      Set-Content -Path "pwsh.json" -Value $payload -NoNewline
"#,
    )
    .unwrap();

    let res = run_vh(root, &["run", "t_js"], &[]);
    assert_ok(&res, "vh run t_js");
    let js_summary = std::fs::read_to_string(root.join("js.out")).unwrap();
    assert_eq!(
        js_summary,
        "bash:runner-ok|sh:runner-ok|py:runner-ok|portable:runner-ok"
    );
    assert!(root.join("exec.out").is_file());

    let require_pwsh = std::env::var("VAELHEARTH_REQUIRE_PWSH_E2E").as_deref() == Ok("1");
    if let Some(path_env) = resolve_pwsh_path_env() {
        let pwsh_out = run_vh(root, &["run", "t_pwsh"], &[("PATH", &path_env)]);
        assert_ok(&pwsh_out, "vh run t_pwsh");
        let raw = std::fs::read_to_string(root.join("pwsh-work/pwsh.json")).unwrap();
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["env_val"], "pwsh-env-ok");
        assert!(
            json["cwd"].as_str().unwrap_or("").ends_with("pwsh-work"),
            "unexpected pwsh cwd: {raw}"
        );
    } else if require_pwsh {
        let pwsh_out = run_vh(root, &["run", "t_pwsh"], &[]);
        assert_ok(&pwsh_out, "vh run t_pwsh (required)");
    } else {
        eprintln!(
            "skipping pwsh runner e2e because pwsh binary is unavailable and VAELHEARTH_REQUIRE_PWSH_E2E != 1"
        );
    }
}

#[test]
fn e2e_cwd_and_force_flags() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("nested/work")).unwrap();
    std::fs::create_dir_all(root.join("cli-cwd")).unwrap();

    std::fs::write(
        root.join("vaelenv.yaml"),
        r#"
format_version: 1
tasks:
  check_cwd:
    use: bash
    cwd: nested/work
    run: "pwd -P > cwd.txt"
  manifest_cwd:
    use: bash
    run: "pwd -P > cli_cwd.txt"
  conditional_task:
    if: "false"
    use: bash
    run: "echo forced >> forced.log"
  predicate_forced:
    if: "false"
    force: "env.FORCE_RUN == '1'"
    use: bash
    run: "echo predicate-forced > pred_forced.txt"
jobs:
  job_cwd:
    steps:
      - name: record_job_cwd
        use: bash
        run: "pwd -P > job_cwd.txt"
"#,
    )
    .unwrap();

    assert_ok(&run_vh(root, &["run", "check_cwd"], &[]), "check_cwd");
    let recorded = std::fs::read_to_string(root.join("nested/work/cwd.txt")).unwrap();
    assert_eq!(
        Path::new(recorded.trim()).canonicalize().unwrap(),
        root.join("nested/work").canonicalize().unwrap()
    );

    assert_ok(
        &run_vh(root, &["run", "--cwd", "cli-cwd", "manifest_cwd"], &[]),
        "run --cwd",
    );
    let cli_rec = std::fs::read_to_string(root.join("cli-cwd/cli_cwd.txt")).unwrap();
    assert_eq!(
        Path::new(cli_rec.trim()).canonicalize().unwrap(),
        root.join("cli-cwd").canonicalize().unwrap()
    );

    assert_ok(
        &run_vh(root, &["job", "run", "--cwd", "cli-cwd", "job_cwd"], &[]),
        "job run --cwd",
    );
    let job_rec = std::fs::read_to_string(root.join("cli-cwd/job_cwd.txt")).unwrap();
    assert_eq!(
        Path::new(job_rec.trim()).canonicalize().unwrap(),
        root.join("cli-cwd").canonicalize().unwrap()
    );

    assert_ok(
        &run_vh(
            root,
            &["exec", "--cwd", "cli-cwd", "--", "touch", "exec_cwd.txt"],
            &[],
        ),
        "exec --cwd",
    );
    assert!(root.join("cli-cwd/exec_cwd.txt").is_file());

    assert_ok(
        &run_vh(root, &["run", "conditional_task"], &[]),
        "conditional skipped",
    );
    assert!(!root.join("forced.log").exists());

    assert_ok(
        &run_vh(root, &["run", "-F", "conditional_task"], &[]),
        "conditional --force",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("forced.log"))
            .unwrap()
            .trim(),
        "forced"
    );

    assert_ok(
        &run_vh(root, &["run", "predicate_forced"], &[("FORCE_RUN", "1")]),
        "predicate force",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("pred_forced.txt"))
            .unwrap()
            .trim(),
        "predicate-forced"
    );
}

#[test]
fn e2e_timeout_allow_failure_and_always_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("vaelenv.yaml"),
        r#"
format_version: 1
tasks:
  slow_timeout:
    timeout: 1
    use: bash
    run: "sleep 10"
jobs:
  failure_with_cleanup:
    steps:
      - name: s1_fail
        use: bash
        run: "exit 2"
      - name: s2_skipped
        use: bash
        run: "touch should_not_exist.txt"
      - name: s3_cleanup
        if: "always"
        use: bash
        run: "echo cleaned > cleanup.txt"
  allow_failure_job:
    steps:
      - name: s1_soft_fail
        allow_failure: true
        use: bash
        run: "exit 3"
      - name: s2_after_soft_fail
        use: bash
        run: "echo continued > continued.txt"
"#,
    )
    .unwrap();

    let started = Instant::now();
    let timed = run_vh(root, &["run", "slow_timeout"], &[]);
    assert!(!timed.status.success(), "slow_timeout must fail");
    assert!(
        started.elapsed().as_secs() < 6,
        "timeout took too long: {:?}",
        started.elapsed()
    );

    let job_fail = run_vh(root, &["job", "run", "failure_with_cleanup"], &[]);
    assert!(!job_fail.status.success());
    assert!(!root.join("should_not_exist.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("cleanup.txt"))
            .unwrap()
            .trim(),
        "cleaned"
    );

    assert_ok(
        &run_vh(root, &["job", "run", "allow_failure_job"], &[]),
        "allow_failure_job",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("continued.txt"))
            .unwrap()
            .trim(),
        "continued"
    );
}

#[test]
fn e2e_dag_hooks_extends_parameters_and_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("vaelenv.yaml"),
        r#"
format_version: 1
tasks:
  base_tpl:
    template: true
    use: vaeljs
    parameters:
      - name: flavor
        default: base
    run: |
      import { writeTextFile } from "vael:fs";
      import { params } from "vael:tasks";
      writeTextFile("tpl.txt", params.flavor);
  pre_hook:
    use: bash
    run: "echo pre > order.log"
  post_hook:
    use: bash
    run: "echo post >> order.log"
  produce:
    extends: base_tpl
    before: [pre_hook]
    after: [post_hook]
    use: vaeljs
    run: |
      import { setOutput } from "vael:tasks";
      setOutput("artifact", "v1-ok");
  consume:
    needs: [produce]
    if: "outputs.produce.artifact == 'v1-ok'"
    use: bash
    run: "echo consumed >> order.log"
"#,
    )
    .unwrap();

    assert_ok(&run_vh(root, &["run", "consume"], &[]), "dag hooks consume");
    let order = std::fs::read_to_string(root.join("order.log")).unwrap();
    let lines: Vec<&str> = order.lines().collect();
    assert_eq!(lines, ["pre", "post", "consumed"]);
}

const PORTABLE_MANIFEST: &str = r#"
format_version: 1
env:
  P_MODE: portable-zero-shell
tasks:
  portable_default:
    env:
      PATH: ""
    run: |
      export ITEM="val"
      dotenv "portable.env"
      MSG="$(printf '%s:%s' $ITEM $FROM_DOTENV)"
      if -n "$MSG" {
        echo "$MSG:{{ .context }}:{{ .os.platform }}" | cat -n > portable-default.txt
      } else {
        exit 1
      }
      mkdir_unused_no="$(pwd)"
      pushd sub > pstack.txt
      pwd > sub_pwd.txt
      popd > pstack_pop.txt
  shell_alias:
    needs: [portable_default]
    use: shell
    env:
      PATH: ""
    run: |
      (echo "first" && echo "second") > shell-alias.txt
      (exit 1) || echo "recovered" >> shell-alias.txt
  vrun_file:
    needs: [shell_alias]
    use: vrun
    args: ["world"]
    env:
      PATH: ""
    run: scripts/greet.vrun
  vaeljs_shell:
    needs: [vrun_file]
    use: vaeljs
    run: |
      import { shellSync } from "vael:exec";
      import { writeTextFile } from "vael:fs";
      const res = shellSync(
        'MSG="$(printf "%s=%02d" ok 7)" && echo "$MSG" | cat -n',
        { env: { PATH: "" }, args: ["ignored"] }
      );
      if (!res.success || res.code !== 0) {
        throw new Error(`shellSync failed: ${res.stderrText()}`);
      }
      writeTextFile("js-shell.txt", res.text().trim());
"#;

#[test]
fn e2e_portable_shell_without_external_shells() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(root.join("portable.env"), "FROM_DOTENV=dotenv-ok\n").unwrap();
    std::fs::write(
        root.join("scripts/greet.vrun"),
        "echo \"vrun:$1:{{ .env.P_MODE }}\" > vrun-file.txt\n",
    )
    .unwrap();
    std::fs::write(root.join("vaelenv.yaml"), PORTABLE_MANIFEST).unwrap();

    assert_ok(
        &run_vh(root, &["run", "vaeljs_shell"], &[]),
        "vh run vaeljs_shell (zero-shell portable)",
    );

    let default_out = std::fs::read_to_string(root.join("portable-default.txt")).unwrap();
    assert!(
        default_out.contains(&format!(
            "1\tval:dotenv-ok:default:{}",
            std::env::consts::OS
        )),
        "unexpected portable_default output: {default_out:?}"
    );
    let sub_pwd = std::fs::read_to_string(root.join("sub/sub_pwd.txt")).unwrap();
    assert_eq!(
        Path::new(sub_pwd.trim()).canonicalize().unwrap(),
        root.join("sub").canonicalize().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("shell-alias.txt"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["first", "second", "recovered"]
    );
    assert_eq!(
        std::fs::read_to_string(root.join("vrun-file.txt"))
            .unwrap()
            .trim(),
        "vrun:world:portable-zero-shell"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("js-shell.txt"))
            .unwrap()
            .trim(),
        "1\tok=07"
    );
}

const HELPERS_TS: &str = r#"
import { task, setOutput } from "vael:tasks";
import { shellSync } from "vael:exec";

export function registerHelperTasks(): void {
  task("portable_helper", {
    run() {
      const sh = shellSync(
        'MSG="$(printf "%s:%02d" helper 9)" && echo "$MSG" | cat -n',
        { env: { PATH: "" } }
      );
      if (!sh.success || sh.code !== 0) {
        throw new Error(`helper shellSync failed: ${sh.stderrText()}`);
      }
      setOutput("shellLine", sh.text().trim());
      setOutput("tag", "helper-ok");
    },
  });
}
"#;

const VAELENV_TS: &str = r#"
import { defineEnv, env, context } from "vael:hearth";
import { task, job, setOutput, getOutput } from "vael:tasks";
import { writeTextFile } from "vael:fs";
import { registerHelperTasks } from "./helpers.ts";

defineEnv({
  env: {
    APP_MODE: "ts-e2e",
  },
  dotenv: [".env"],
});

registerHelperTasks();

task("ts_prep", {
  needs: ["portable_helper"],
  run() {
    const tag = getOutput("portable_helper", "tag");
    const banner = `${tag}:${env.get("APP_MODE")}:${env.get("TS_DOTENV")}:${context()}`;
    setOutput("banner", banner);
  },
});

task("ts_forced", {
  if: "false",
  force: "env.FORCE_TS == '1'",
  cwd: "ts-sub",
  run() {
    writeTextFile("forced.txt", "ts-forced-ok");
  },
});

task("ts_cleanup", {
  run() {
    writeTextFile("ts-cleanup.txt", "cleaned-from-ts");
  },
});

task("ts_fail", {
  run() {
    throw new Error("intentional-ts-fail");
  },
});

job("ts_pipeline", {
  steps: [
    "ts_prep",
    {
      id: "verify_step",
      run() {
        const banner = getOutput("ts_prep", "banner");
        const shellLine = getOutput("portable_helper", "shellLine");
        writeTextFile(
          "ts-job-proof.json",
          JSON.stringify({ banner, shellLine })
        );
      },
    },
  ],
});

job("ts_fail_cleanup", {
  steps: [
    { task: "ts_fail" },
    { id: "after_fail_cleanup", task: "ts_cleanup", if: "always" },
  ],
});
"#;

#[test]
fn e2e_vaelenv_ts_tasks_and_jobs_imports() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("ts-sub")).unwrap();
    std::fs::write(root.join(".env"), "TS_DOTENV=from-dotenv\n").unwrap();
    std::fs::write(root.join("helpers.ts"), HELPERS_TS).unwrap();
    std::fs::write(root.join("vaelenv.ts"), VAELENV_TS).unwrap();

    let val = run_vh(root, &["validate", "--format", "json"], &[]);
    assert_ok(&val, "ts validate");
    let val_json: serde_json::Value = serde_json::from_slice(&val.stdout).unwrap();
    assert_eq!(val_json["valid"], true);

    assert_ok(
        &run_vh(root, &["run", "ts_forced"], &[]),
        "ts_forced skipped",
    );
    assert!(!root.join("ts-sub/forced.txt").exists());

    assert_ok(
        &run_vh(root, &["run", "ts_forced"], &[("FORCE_TS", "1")]),
        "ts_forced with FORCE_TS",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("ts-sub/forced.txt")).unwrap(),
        "ts-forced-ok"
    );

    assert_ok(
        &run_vh(root, &["job", "run", "ts_pipeline"], &[]),
        "ts_pipeline",
    );
    let proof_raw = std::fs::read_to_string(root.join("ts-job-proof.json")).unwrap();
    let proof: serde_json::Value = serde_json::from_str(&proof_raw).unwrap();
    assert_eq!(proof["banner"], "helper-ok:ts-e2e:from-dotenv:default");
    assert_eq!(proof["shellLine"], "1\thelper:09");

    let fail_job = run_vh(root, &["job", "run", "ts_fail_cleanup"], &[]);
    assert!(!fail_job.status.success(), "ts_fail_cleanup must fail");
    let fail_err = String::from_utf8_lossy(&fail_job.stderr);
    assert!(
        fail_err.contains("intentional-ts-fail"),
        "expected JS error message in stderr, got:\n{fail_err}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("ts-cleanup.txt")).unwrap(),
        "cleaned-from-ts"
    );

    let exported = run_vh(root, &["export", "--kind", "yaml"], &[]);
    assert_ok(&exported, "ts export yaml");
    let yaml = String::from_utf8_lossy(&exported.stdout);
    assert!(yaml.contains("ts_prep"), "exported YAML missing ts_prep");
    assert!(
        yaml.contains("ts_pipeline"),
        "exported YAML missing ts_pipeline"
    );
}
