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

#[cfg(unix)]
fn write_and_run_multi_runner_tasks(root: &Path) {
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
    run: "echo exec:$SHARED_TOKEN > exec.out"
  t_raw:
    needs: [t_exec]
    use: raw
    run: "touch"
    args: ["raw.out"]
  t_js:
    needs: [t_raw]
    use: vaeljs
    run: |
      import { readTextFile, writeTextFile } from "vael:fs";
      const summary = [
        readTextFile("bash.out").trim(),
        readTextFile("sh.out").trim(),
        readTextFile("python.out").trim(),
        readTextFile("portable.out").trim(),
        readTextFile("exec.out").trim(),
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
        "bash:runner-ok|sh:runner-ok|py:runner-ok|portable:runner-ok|exec:runner-ok"
    );
    assert!(root.join("raw.out").is_file());
}

#[cfg(not(unix))]
fn write_and_run_multi_runner_tasks(root: &Path) {
    std::fs::write(
        root.join("vaelenv.yaml"),
        r#"
format_version: 1
env:
  SHARED_TOKEN: runner-ok
  VH_PWSH_ENV: pwsh-env-ok
tasks:
  t_portable:
    use: portable
    run: "echo portable:$SHARED_TOKEN > portable.out"
  t_exec:
    needs: [t_portable]
    use: exec
    run: "echo exec:$SHARED_TOKEN > exec.out"
  t_js:
    needs: [t_exec]
    use: vaeljs
    run: |
      import { readTextFile, writeTextFile } from "vael:fs";
      const summary = [
        readTextFile("portable.out").trim(),
        readTextFile("exec.out").trim(),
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
    assert_eq!(js_summary, "portable:runner-ok|exec:runner-ok");
}

#[test]
fn e2e_multi_runner_tasks_including_pwsh() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("pwsh-work")).unwrap();
    write_and_run_multi_runner_tasks(root);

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
    use: portable
    cwd: nested/work
    run: "pwd > cwd.txt"
  manifest_cwd:
    use: portable
    run: "pwd > cli_cwd.txt"
  conditional_task:
    if: "false"
    use: portable
    run: "echo forced >> forced.log"
  predicate_forced:
    if: "false"
    force: "env.FORCE_RUN == '1'"
    use: portable
    run: "echo predicate-forced > pred_forced.txt"
jobs:
  job_cwd:
    steps:
      - name: record_job_cwd
        use: portable
        run: "pwd > job_cwd.txt"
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

    #[cfg(windows)]
    let exec_args = [
        "exec",
        "--cwd",
        "cli-cwd",
        "--",
        "cmd",
        "/C",
        "type nul > exec_cwd.txt",
    ];
    #[cfg(not(windows))]
    let exec_args = ["exec", "--cwd", "cli-cwd", "--", "touch", "exec_cwd.txt"];
    assert_ok(&run_vh(root, &exec_args, &[]), "exec --cwd");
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

    #[cfg(windows)]
    let (slow_use, slow_run) = ("cmd", "ping -n 11 127.0.0.1 > nul");
    #[cfg(not(windows))]
    let (slow_use, slow_run) = ("bash", "sleep 10");

    std::fs::write(
        root.join("vaelenv.yaml"),
        format!(
            r#"
format_version: 1
tasks:
  slow_timeout:
    timeout: 1
    use: {slow_use}
    run: "{slow_run}"
jobs:
  failure_with_cleanup:
    steps:
      - name: s1_fail
        use: portable
        run: "exit 2"
      - name: s2_skipped
        use: portable
        run: "echo bad > should_not_exist.txt"
      - name: s3_cleanup
        if: "always"
        use: portable
        run: "echo cleaned > cleanup.txt"
  allow_failure_job:
    steps:
      - name: s1_soft_fail
        allow_failure: true
        use: portable
        run: "exit 3"
      - name: s2_after_soft_fail
        use: portable
        run: "echo continued > continued.txt"
"#
        ),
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
    use: portable
    run: "echo pre > order.log"
  post_hook:
    use: portable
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
    use: portable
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
    use: exec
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
import { defineConfig, env, context } from "vael:hearth";
import { task, job, setOutput, getOutput } from "vael:tasks";
import { writeTextFile } from "vael:fs";
import { registerHelperTasks } from "./helpers.ts";

defineConfig({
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

const VAELENV_RETURN_TS: &str = r#"
import { task, job, getOutput } from "vael:tasks";
import { writeTextFile } from "vael:fs";

task("producer", {
  run() {
    return { value: "test", count: 3 };
  },
});

task("async_producer", {
  needs: ["producer"],
  async run() {
    return { asyncTag: `${getOutput("producer", "value")}-async` };
  },
});

task("async_void", {
  needs: ["async_producer"],
  async run() {},
});

task("consumer", {
  needs: ["async_void"],
  if: "outputs.producer.value == 'test'",
  run() {
    writeTextFile(
      "return-proof.txt",
      `${getOutput("producer", "value")}:${getOutput("producer", "count")}:${getOutput("async_producer", "asyncTag")}`
    );
  },
});

task("return_err", {
  run() {
    return new Error("returned-error-fail");
  },
});

task("return_promise_err", {
  async run() {
    return new Error("promised-error-fail");
  },
});

job("err_with_cleanup", {
  steps: [
    { task: "return_err" },
    {
      id: "cleanup",
      if: "always",
      run() {
        writeTextFile("err-cleanup.txt", "cleaned");
      },
    },
  ],
});
"#;

#[test]
fn e2e_vaelenv_ts_run_return_outputs_error_and_promises() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("vaelenv.ts"), VAELENV_RETURN_TS).unwrap();

    assert_ok(
        &run_vh(root, &["run", "consumer"], &[]),
        "ts return consumer",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("return-proof.txt")).unwrap(),
        "test:3:test-async"
    );

    let async_err = run_vh(root, &["run", "return_promise_err"], &[]);
    assert!(!async_err.status.success(), "return_promise_err must fail");
    let async_stderr = String::from_utf8_lossy(&async_err.stderr);
    assert!(
        async_stderr.contains("promised-error-fail"),
        "expected promised-error-fail in stderr, got:\n{async_stderr}"
    );

    let err_job = run_vh(root, &["job", "run", "err_with_cleanup"], &[]);
    assert!(!err_job.status.success(), "err_with_cleanup must fail");
    let job_stderr = String::from_utf8_lossy(&err_job.stderr);
    assert!(
        job_stderr.contains("returned-error-fail"),
        "expected returned-error-fail in stderr, got:\n{job_stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("err-cleanup.txt")).unwrap(),
        "cleaned"
    );
}

const VAELENV_CTX_TS: &str = r#"
import { defineConfig } from "vael:hearth";
import { task, job } from "vael:tasks";
import { writeTextFile } from "vael:fs";

defineConfig({
  env: {
    CTX_VAR: "ctx-env-ok",
  },
});

task("seed", {
  run() {
    return { greeting: "hello-ctx" };
  },
});

task("worker", {
  id: "worker_id",
  description: "Worker task metadata",
  help: "Runs with TaskContext",
  cwd: "ctx-sub",
  needs: ["seed"],
  args: ["alpha"],
  timeout: 30,
  run(ctx) {
    return {
      summary: [
        ctx.id,
        ctx.name,
        ctx.kind,
        ctx.description,
        ctx.meta.help,
        ctx.needs.join(","),
        ctx.context,
        ctx.args.join(","),
        String(ctx.force),
        String(ctx.timeout),
        ctx.env.CTX_VAR,
        ctx.env.get("CTX_VAR"),
        ctx.outputs.seed.greeting,
        ctx.cwd.endsWith("ctx-sub") ? "cwd-ok" : ctx.cwd,
        ctx.projectRoot,
      ].join("|"),
    };
  },
});

job("ctx_job", {
  steps: [
    { task: "worker" },
    {
      id: "inspect_step",
      name: "Inspect Step",
      run(ctx) {
        writeTextFile(
          "ctx-proof.json",
          JSON.stringify({
            kind: ctx.kind,
            id: ctx.id,
            name: ctx.name,
            workerSummary: ctx.outputs.worker.summary,
          })
        );
      },
    },
    {
      id: "zero_arg_step",
      run() {
        writeTextFile("zero-arg.txt", "still-works");
      },
    },
  ],
});
"#;

#[test]
fn e2e_vaelenv_ts_run_task_context() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("ctx-sub")).unwrap();
    std::fs::write(root.join("vaelenv.ts"), VAELENV_CTX_TS).unwrap();

    assert_ok(
        &run_vh(root, &["job", "run", "-F", "ctx_job"], &[]),
        "ctx_job",
    );
    let proof_raw = std::fs::read_to_string(root.join("ctx-proof.json")).unwrap();
    let proof: serde_json::Value = serde_json::from_str(&proof_raw).unwrap();
    assert_eq!(proof["kind"], "step");
    assert_eq!(proof["id"], "inspect_step");
    assert_eq!(proof["name"], "Inspect Step");

    let expected_root = root.canonicalize().unwrap().to_string_lossy().into_owned();
    let summary = proof["workerSummary"].as_str().unwrap();
    assert!(
        summary.starts_with(
            "worker_id|worker|task|Worker task metadata|Runs with TaskContext|seed|default|alpha|true|30|ctx-env-ok|ctx-env-ok|hello-ctx|cwd-ok|"
        ),
        "unexpected worker summary: {summary}"
    );
    assert!(
        Path::new(summary.rsplit('|').next().unwrap())
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            == expected_root,
        "unexpected projectRoot in summary: {summary}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("zero-arg.txt")).unwrap(),
        "still-works"
    );
}

const VAELENV_INPUTS_HELP_TS: &str = r#"
import { task } from "vael:tasks";
import { writeTextFile } from "vael:fs";

task("deploy", {
  desc: "Deploy service artifact",
  help: "Deploys to target environment.\nExample: vh deploy -i target=prod",
  inputs: {
    env: { type: "string", default: "staging", desc: "Target environment" },
    target: { type: "string", required: true, desc: "Cluster target name" },
    dry: false,
  },
  run(ctx) {
    writeTextFile(
      "deploy-out.txt",
      `${ctx.desc}|${ctx.inputs.env}|${ctx.inputs.target}|${ctx.inputs.dry}|${ctx.getInput("target")}`
    );
  },
});
"#;

#[test]
fn e2e_task_inputs_desc_and_cli_help() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("vaelenv.ts"), VAELENV_INPUTS_HELP_TS).unwrap();

    for help_args in [
        &["deploy", "--help"][..],
        &["deploy", "-h"][..],
        &["run", "deploy", "--help"][..],
        &["run", "deploy", "-h"][..],
    ] {
        let h = run_vh(root, help_args, &[]);
        assert_ok(&h, &format!("vh {help_args:?}"));
        let out = String::from_utf8_lossy(&h.stdout);
        assert!(
            out.contains("Deploy service artifact"),
            "{help_args:?}: {out}"
        );
        assert!(
            out.contains("Deploys to target environment."),
            "{help_args:?}: {out}"
        );
        assert!(
            out.contains("target (string, required)"),
            "{help_args:?}: {out}"
        );
        assert!(
            out.contains("env (string, optional, default=staging)"),
            "{help_args:?}: {out}"
        );
        assert!(!root.join("deploy-out.txt").exists(), "help ran the task!");
    }

    let cli_help = run_vh(root, &["run", "--help"], &[]);
    assert_ok(&cli_help, "vh run --help");
    let cli_help_out = String::from_utf8_lossy(&cli_help.stdout);
    assert!(cli_help_out.contains("--input"), "{cli_help_out}");

    let missing = run_vh(root, &["run", "deploy"], &[]);
    assert!(
        !missing.status.success(),
        "missing required input must fail"
    );
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("VH205"),
        "stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    assert_ok(
        &run_vh(
            root,
            &["run", "deploy", "-i", "target=prod-us", "-i", "env=prod"],
            &[],
        ),
        "vh run deploy with inputs",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("deploy-out.txt")).unwrap(),
        "Deploy service artifact|prod|prod-us|false|prod-us"
    );

    // Also verify YAML `desc:` and `inputs:` shorthand parsing + resolution.
    let yaml_dir = tempfile::tempdir().unwrap();
    let yroot = yaml_dir.path();
    std::fs::write(
        yroot.join("vaelenv.yaml"),
        r#"
format_version: 1
tasks:
  greet:
    desc: Short YAML desc
    help: Run greet --help check
    inputs:
      who: world
      count: 2
    run: "echo {{ .inputs.who }}:{{ .inputs.count }} > yaml-greet.txt"
"#,
    )
    .unwrap();
    assert_ok(
        &run_vh(yroot, &["run", "greet", "-i", "who=vael"], &[]),
        "yaml inputs",
    );
    assert_eq!(
        std::fs::read_to_string(yroot.join("yaml-greet.txt"))
            .unwrap()
            .trim(),
        "vael:2"
    );
    let yh = run_vh(yroot, &["greet", "-h"], &[]);
    assert_ok(&yh, "vh greet -h");
    assert!(String::from_utf8_lossy(&yh.stdout).contains("Short YAML desc"));
}

/// Parse a `<start>,<end>` timestamp pair written by a parallel e2e job.
fn parse_parallel_window(dir: &std::path::Path, name: &str) -> (i64, i64) {
    let content = std::fs::read_to_string(dir.join(name)).unwrap();
    let mut parts = content.trim().split(',');
    let parse = |label: &str, value: Option<&str>| -> i64 {
        value
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("invalid {label} timestamp in {name}: {content:?}"))
    };
    (parse("start", parts.next()), parse("end", parts.next()))
}

#[test]
fn e2e_parallel_matrix_and_fail_fast() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("vaelenv.yaml"),
        r#"
format_version: 1
jobs:
  a:
    steps:
      - use: vaeljs
        run: |
          import { sleep } from "vael:concurrency";
          import { writeTextFile } from "vael:fs";
          const start = Date.now(); await sleep(300);
          writeTextFile("a.txt", "a\n"); writeTextFile("a.time", `${start},${Date.now()}\n`);
  b:
    steps:
      - use: vaeljs
        run: |
          import { sleep } from "vael:concurrency";
          import { writeTextFile } from "vael:fs";
          const start = Date.now(); await sleep(300);
          writeTextFile("b.txt", "b\n"); writeTextFile("b.time", `${start},${Date.now()}\n`);
  m:
    strategy:
      max-parallel: 2
      matrix:
        target: [x, y, z]
    steps:
      - use: vaeljs
        run: |
          import { sleep } from "vael:concurrency";
          import { env } from "vael:hearth";
          import { writeTextFile } from "vael:fs";
          await sleep(200);
          const t = env.get("MATRIX_TARGET");
          writeTextFile(`m-${t}.txt`, `${t}:${t}\n`);
  join:
    needs: [a, b, m]
    steps:
      - use: vaeljs
        run: |
          import { readTextFile, writeTextFile } from "vael:fs";
          const txt = ["a.txt", "b.txt", "m-x.txt", "m-y.txt", "m-z.txt"].map((p) => readTextFile(p)).join("");
          writeTextFile("joined.txt", txt);
  ff_true:
    strategy:
      fail-fast: true
      max-parallel: 1
      matrix:
        item: [first, second]
    steps:
      - use: portable
        run: |
          echo "${{ matrix.item }}" >> ff_true.log
          if "${{ matrix.item }}" = "first" { exit 1 }
  ff_false:
    strategy:
      fail-fast: false
      max-parallel: 2
      matrix:
        item: [first, second]
    steps:
      - use: portable
        run: |
          echo "${{ matrix.item }}" >> ff_false.log
          if "${{ matrix.item }}" = "first" { exit 1 }
"#,
    )
    .unwrap();

    // Parallel execution: prove `a` and `b` overlapped in time via the
    // timestamps they recorded around their sleeps. This is deterministic
    // regardless of wall-clock contention on the CI runner (a pure
    // `< 950ms` elapsed assertion flaked on contended macos-15-intel).
    assert_ok(
        &run_vh(root, &["job", "run", "-j", "4", "join"], &[]),
        "parallel diamond+matrix join",
    );
    let (a_start, a_end) = parse_parallel_window(root, "a.time");
    let (b_start, b_end) = parse_parallel_window(root, "b.time");
    assert!(
        a_start < b_end && b_start < a_end,
        "expected a and b to overlap in time, got a=[{a_start},{a_end}] b=[{b_start},{b_end}]"
    );
    let joined = std::fs::read_to_string(root.join("joined.txt")).unwrap();
    assert!(joined.contains("x:x") && joined.contains("y:y") && joined.contains("z:z"));

    // fail_fast: true skips/cancels queued second cell when first fails.
    let ff1 = run_vh(root, &["job", "run", "ff_true"], &[]);
    assert!(!ff1.status.success());
    assert_eq!(
        std::fs::read_to_string(root.join("ff_true.log"))
            .unwrap()
            .trim(),
        "first"
    );

    // fail_fast: false still executes second cell even though first failed.
    let ff2 = run_vh(root, &["job", "run", "ff_false"], &[]);
    assert!(!ff2.status.success());
    let ff2_log = std::fs::read_to_string(root.join("ff_false.log")).unwrap();
    assert!(
        ff2_log.contains("first") && ff2_log.contains("second"),
        "{ff2_log}"
    );
}

const JS_HOOKS_MANIFEST: &str = r#"
import { platform } from "vael:os";
import { task, job } from "vael:tasks";
import { writeTextFile } from "vael:fs";

task("cond_fn", {
  if: (ctx) => ctx.env.ENABLE === "1",
  force: (ctx) => ctx.inputs.bypass === "yes",
  run() {
    writeTextFile("cond_fn.txt", "ran");
  },
});

task("async_cond", {
  async if(ctx) {
    return ctx.inputs.mode === "deploy";
  },
  run(ctx) {
    writeTextFile("async_cond.txt", ctx.inputs.mode);
  },
});

task("str_parity", {
  if: "env.STR_FLAG == 'yes'",
  run() {
    writeTextFile("str_parity.txt", "string-ok");
  },
});

task("js_timeout", {
  uses: platform === "windows" ? "cmd" : "bash",
  async timeout() {
    return 1;
  },
  run: platform === "windows" ? "ping -n 6 127.0.0.1 > nul" : "sleep 5",
});

job("recovery_job", {
  steps: [
    {
      id: "fail_step",
      uses: "portable",
      run: "exit 2",
    },
    {
      id: "normal_after",
      if: (ctx) => ctx.env.RUN_NORMAL === "1",
      run() {
        writeTextFile("should_not_run.txt", "bad");
      },
    },
    {
      id: "js_cleanup",
      if: (ctx) => ctx.failure,
      run() {
        writeTextFile("js_cleanup.txt", "cleaned-by-js-if");
      },
    },
  ],
});
"#;

#[test]
fn e2e_js_if_force_timeout_function_hooks_and_string_parity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    std::fs::write(root.join("vaelenv.ts"), JS_HOOKS_MANIFEST).unwrap();

    // Function if=false -> skipped; force function=true -> overrides and runs.
    assert_ok(&run_vh(root, &["run", "cond_fn"], &[]), "cond_fn skip");
    assert!(!root.join("cond_fn.txt").exists());
    assert_ok(
        &run_vh(root, &["run", "-i", "bypass=yes", "cond_fn"], &[]),
        "cond_fn forced by function",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("cond_fn.txt")).unwrap(),
        "ran"
    );

    // Async if predicate function.
    assert_ok(
        &run_vh(root, &["run", "-i", "mode=deploy", "async_cond"], &[]),
        "async_cond",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("async_cond.txt")).unwrap(),
        "deploy"
    );

    // String predicate behaves identically to YAML.
    assert_ok(
        &run_vh(root, &["run", "-e", "STR_FLAG=yes", "str_parity"], &[]),
        "str_parity",
    );
    assert_eq!(
        std::fs::read_to_string(root.join("str_parity.txt")).unwrap(),
        "string-ok"
    );

    // Async JS timeout hook kills slow command cleanly in ~1s.
    let t0 = Instant::now();
    let timed = run_vh(root, &["run", "js_timeout"], &[]);
    assert!(!timed.status.success(), "js_timeout must fail");
    assert!(t0.elapsed().as_secs() < 4);

    // JS `if: (ctx) => ctx.failure` recovery step runs after prior failure while normal fn step skips.
    let rec = run_vh(
        root,
        &["job", "run", "-e", "RUN_NORMAL=1", "recovery_job"],
        &[],
    );
    assert!(!rec.status.success());
    assert!(!root.join("should_not_run.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("js_cleanup.txt")).unwrap(),
        "cleaned-by-js-if"
    );
}

#[cfg(unix)]
fn isolation_manifest(extra_bin_str: &str) -> String {
    format!(
        r#"
import {{ task, job }} from "vael:tasks";
import {{ writeTextFile }} from "vael:fs";

task("emitter", {{
  uses: "bash",
  run: `
export LOCAL_LEAK="should-not-leak"
echo "::add-mask::super-secret-xyz"
echo "secret check: super-secret-xyz"
echo "::set-output name=cmdOut::cmd-val"
echo "::set-env name=SHARED_CMD::from-cmd"
echo "FILE_ENV=from-file" >> "$VH_ENV"
{{
  echo "HEREDOC_VAR<<EOF"
  echo "line1"
  echo "line2"
  echo "EOF"
}} >> "$VH_ENV"
echo "fileOut=file-val" >> "$VH_OUTPUT"
echo "{extra_bin_str}" >> "$VH_PATH"
`,
}});

task("js_emitter", {{
  needs: ["emitter"],
  run(ctx) {{
    ctx.env.set("JS_LOCAL_LEAK", "js-no-leak");
    ctx.exportEnv("JS_EXPORTED", "from-js-export");
    ctx.addMask("js-secret-999");
    console.log("js log js-secret-999");
    return {{ fromRet: "ret-ok" }};
  }},
}});

job("isolation_pipeline", {{
  steps: [
    "emitter",
    "js_emitter",
    {{
      id: "verify_bash",
      uses: "bash",
      run: `
vh-custom-hello > result.txt
printf 'LEAK=%s|JS_LEAK=%s|CMD_OUT=%s|FILE_OUT=%s|JS_EXP=%s|MULTI=%s\n' \
  "\${{LOCAL_LEAK:-none}}" \
  "\${{JS_LOCAL_LEAK:-none}}" \
  "$SHARED_CMD" \
  "unused" \
  "$JS_EXPORTED" \
  "\$(printf '%s' "$HEREDOC_VAR" | tr '\n' ',')" >> result.txt
`,
    }},
    {{
      id: "verify_js",
      run(ctx) {{
        writeTextFile("js_verify.txt", [
          ctx.env.get("LOCAL_LEAK") ?? "none",
          ctx.env.get("JS_LOCAL_LEAK") ?? "none",
          ctx.env.get("SHARED_CMD") ?? "none",
          ctx.env.get("FILE_ENV") ?? "none",
          ctx.env.get("JS_EXPORTED") ?? "none",
          ctx.outputs.emitter.cmdOut,
          ctx.outputs.emitter.fileOut,
          ctx.outputs.js_emitter.fromRet,
        ].join("|"));
      }},
    }},
  ],
}});
"#
    )
}

#[cfg(unix)]
#[test]
fn e2e_subprocess_isolation_command_logging_and_file_commands() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let extra_bin = root.join("custom-bin");
    std::fs::create_dir_all(&extra_bin).unwrap();
    let tool_path = extra_bin.join("vh-custom-hello");
    std::fs::write(
        &tool_path,
        "#!/bin/sh\necho \"tool-ran:$SHARED_CMD:$FILE_ENV\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let script = isolation_manifest(&extra_bin.to_string_lossy());
    std::fs::write(root.join("vaelenv.ts"), script).unwrap();

    let out = run_vh(root, &["job", "run", "isolation_pipeline"], &[]);
    assert_ok(&out, "isolation_pipeline");

    let stdout_txt = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout_txt.contains("super-secret-xyz"), "{stdout_txt}");
    assert!(!stdout_txt.contains("js-secret-999"), "{stdout_txt}");
    assert!(stdout_txt.contains("[REDACTED]"), "{stdout_txt}");

    let bash_res = std::fs::read_to_string(root.join("result.txt")).unwrap();
    assert!(
        bash_res.contains("tool-ran:from-cmd:from-file"),
        "{bash_res}"
    );
    assert!(
        bash_res.contains("LEAK=none|JS_LEAK=none|CMD_OUT=from-cmd|FILE_OUT=unused|JS_EXP=from-js-export|MULTI=line1,line2"),
        "{bash_res}"
    );

    let js_res = std::fs::read_to_string(root.join("js_verify.txt")).unwrap();
    assert_eq!(
        js_res,
        "none|none|from-cmd|from-file|from-js-export|cmd-val|file-val|ret-ok"
    );
}

fn dsc_manifest() -> &'static str {
    r#"
import { task, job } from "vael:tasks";
import { writeTextFile, readTextFile } from "vael:fs";

task("normal", {
  run() {
    writeTextFile("normal-ran.txt", "yes");
  },
});

task("ensure_config", {
  state: true,
  async if(ctx) {
    return ctx.state.get("applied") !== "v1";
  },
  run(ctx) {
    let n = 0;
    try { n = Number(readTextFile("config-runs.txt").trim()); } catch (_) {}
    writeTextFile("config-runs.txt", String(n + 1));
    ctx.state.set("applied", "v1");
    return { scope: ctx.meta.stateScope };
  },
});

task("yaml_state", {
  state: true,
  use: "bash",
  if: "state.ready != 'yes'",
  run: `
    echo "tick" >> counter.txt
    echo "::set-state name=ready::yes"
  `,
});

job("provision", {
  steps: ["ensure_config"],
});
"#
}

#[test]
fn e2e_stateful_dsc_tasks_and_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("vaelenv.ts"), dsc_manifest()).unwrap();

    let first = run_vh(root, &["--format", "json", "state", "apply"], &[]);
    assert_ok(&first, "first state apply");
    let first_json: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let names: Vec<&str> = first_json["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        !names.contains(&"normal"),
        "non-stateful task ran: {names:?}"
    );
    assert!(names.contains(&"ensure_config") && names.contains(&"yaml_state"));
    assert_eq!(
        std::fs::read_to_string(root.join("config-runs.txt")).unwrap(),
        "1"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("counter.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let second = run_vh(root, &["--format", "json", "state", "apply"], &[]);
    assert_ok(&second, "second converged state apply");
    let second_json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    for t in second_json["tasks"].as_array().unwrap() {
        assert_eq!(
            t["outcome"], "skipped",
            "expected skipped on convergence: {t}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("counter.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let get_out = run_vh(
        root,
        &["state", "get", "default/ensure_config", "applied"],
        &[],
    );
    assert_ok(&get_out, "state get");
    assert_eq!(String::from_utf8_lossy(&get_out.stdout).trim(), "v1");

    let list_out = run_vh(root, &["--format", "json", "state", "list"], &[]);
    assert_ok(&list_out, "state list");
    let list_json: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json["default/yaml_state"]["ready"], "yes");

    assert_ok(
        &run_vh(root, &["job", "run", "provision"], &[]),
        "job provision",
    );
    let job_get = run_vh(
        root,
        &["state", "get", "default/provision/ensure_config", "applied"],
        &[],
    );
    assert_ok(&job_get, "job-scoped state get");
    assert_eq!(String::from_utf8_lossy(&job_get.stdout).trim(), "v1");

    assert_ok(
        &run_vh(
            root,
            &["state", "set", "default/ensure_config", "applied", "v0"],
            &[],
        ),
        "drift inject",
    );
    assert_ok(&run_vh(root, &["state", "apply"], &[]), "re-converge");
    assert_eq!(
        std::fs::read_to_string(root.join("config-runs.txt")).unwrap(),
        "3"
    );

    assert_ok(
        &run_vh(root, &["state", "clear", "default/ensure_config"], &[]),
        "state clear",
    );
    let after_clear = run_vh(
        root,
        &["state", "get", "default/ensure_config", "applied"],
        &[],
    );
    assert!(
        !after_clear.status.success(),
        "expected not found after clear"
    );
}

fn create_fake_choco(root: &Path) -> std::ffi::OsString {
    let bin_dir = root.join("fake-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let db = root.join("choco-installed.txt");
    let log = root.join("choco-log.txt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let choco = bin_dir.join("choco");
        let script = format!(
            "#!/bin/sh\nset -e\ncase \"$1\" in\n  install)\n    echo \"$*\" >> '{}'\n    shift\n    while [ \"$#\" -gt 0 ]; do case \"$1\" in -y|--) shift ;; *) break ;; esac; done\n    echo \"$1|1.9.0\" >> '{}'\n    ;;\n  list)\n    if [ -f '{}' ]; then cat '{}'; fi\n    ;;\nesac\n",
            log.display(),
            db.display(),
            db.display(),
            db.display(),
        );
        std::fs::write(&choco, script).unwrap();
        std::fs::set_permissions(&choco, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    {
        let choco = bin_dir.join("choco.cmd");
        let script = format!(
            "@echo off\r\nif \"%~1\"==\"install\" goto do_install\r\nif \"%~1\"==\"list\" goto do_list\r\nexit /b 0\r\n:do_install\r\n>>\"{}\" echo %*\r\nshift\r\n:skip_flags\r\nif \"%~1\"==\"-y\" (shift & goto skip_flags)\r\nif \"%~1\"==\"--\" (shift & goto skip_flags)\r\n>>\"{}\" echo %~1^|1.9.0\r\nexit /b 0\r\n:do_list\r\nif exist \"{}\" type \"{}\"\r\nexit /b 0\r\n",
            log.display(),
            db.display(),
            db.display(),
            db.display(),
        );
        std::fs::write(&choco, script).unwrap();
    }
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let paths: Vec<std::path::PathBuf> = std::iter::once(bin_dir)
        .chain(std::env::split_paths(&existing))
        .collect();
    std::env::join_paths(paths).unwrap()
}

#[test]
fn e2e_ospm_registry_choco_and_dsc_convergence() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path_env = create_fake_choco(root);
    let path_env_str = path_env.to_string_lossy().into_owned();

    std::fs::write(
        root.join("vaelenv.ts"),
        r#"
import { task } from "vael:tasks";
import { ospm } from "vael:tools";
import { has as ospmHas } from "vael:ospm";

task("install_terraform", {
  state: true,
  async if(ctx) {
    const choco = ospm.find("choco");
    if (!choco || !ospmHas("choco")) {
      return false;
    }
    const present = await choco.isInstalled("terraform");
    return !present || ctx.state.get("terraform") !== "installed";
  },
  async run(ctx) {
    const choco = ospm.find("choco");
    if (!choco) {
      throw new Error("choco unavailable");
    }
    const res = await choco.install("terraform@latest");
    ctx.state.set("terraform", "installed");
    return { manager: res.manager, ok: res.ok };
  },
});
"#,
    )
    .unwrap();

    let first = run_vh(
        root,
        &["--format", "json", "state", "apply"],
        &[("PATH", &path_env_str)],
    );
    assert_ok(&first, "ospm choco state apply");
    let first_json: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(first_json["tasks"][0]["outcome"], "succeeded");
    let choco_log = std::fs::read_to_string(root.join("choco-log.txt")).unwrap();
    assert_eq!(
        choco_log.lines().collect::<Vec<_>>(),
        vec!["install -y -- terraform"]
    );

    let state_val = run_vh(
        root,
        &["state", "get", "default/install_terraform", "terraform"],
        &[("PATH", &path_env_str)],
    );
    assert_ok(&state_val, "ospm state get");
    assert_eq!(
        String::from_utf8_lossy(&state_val.stdout).trim(),
        "installed"
    );

    let second = run_vh(
        root,
        &["--format", "json", "state", "apply"],
        &[("PATH", &path_env_str)],
    );
    assert_ok(&second, "ospm choco second state apply");
    let second_json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second_json["tasks"][0]["outcome"], "skipped");
    let choco_log_after = std::fs::read_to_string(root.join("choco-log.txt")).unwrap();
    assert_eq!(choco_log_after.lines().count(), 1);

    let strict_out = run_vh(
        root,
        &[
            "--strict-trust",
            "--format",
            "json",
            "state",
            "apply",
            "--force",
        ],
        &[("PATH", &path_env_str)],
    );
    assert!(
        !strict_out.status.success(),
        "expected strict-trust capability denial"
    );
    let strict_combined = format!(
        "{}{}",
        String::from_utf8_lossy(&strict_out.stdout),
        String::from_utf8_lossy(&strict_out.stderr)
    );
    assert!(
        strict_combined.contains("VH501"),
        "missing VH501 in:\n{strict_combined}"
    );
}

#[cfg(unix)]
#[test]
fn e2e_task_context_exec_helpers_inherit_cwd_and_env() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sub = root.join("subwork/nested");
    std::fs::create_dir_all(&sub).unwrap();

    std::fs::write(
        root.join("vaelenv.ts"),
        r#"
import { defineConfig } from "vael:hearth";
import { task } from "vael:tasks";

defineConfig({
  env: {
    PROJ_TOKEN: "proj-ctx-ok",
  },
});

task("exec_helpers", {
  cwd: "subwork",
  env: {
    TASK_TOKEN: "task-ctx-ok",
  },
  async run(ctx) {
    ctx.env.set("MUTATED_TOKEN", "live-ctx-ok");

    const syncOut = ctx
      .outputSync("/bin/sh", ["-c", "printf '%s|%s|%s|%s' \"$(pwd)\" \"$PROJ_TOKEN\" \"$TASK_TOKEN\" \"$MUTATED_TOKEN\""])
      .validate();
    const asyncOut = (
      await ctx
        .cmd("/bin/sh")
        .arg("-c")
        .arg("printf '%s' \"$(pwd)\"")
        .cwd("nested")
        .output()
    ).validate();
    const statusSync = ctx.runSync("/bin/sh", ["-c", "test -d nested"]);
    const statusAsync = await ctx.run("/bin/sh", ["-c", "test \"$TASK_TOKEN\" = task-ctx-ok"]);

    const child = ctx.spawn("/bin/cat", { stdin: "piped", stdout: "piped" });
    await child.writeStdin("streamed-ok");
    child.closeStdin();
    const spawned = (await child.waitWithOutput()).validate();

    return {
      syncOut: syncOut.text(),
      nestedCwd: asyncOut.text(),
      runOk: String(statusSync.success && statusAsync.success),
      spawned: spawned.text(),
    };
  },
});
"#,
    )
    .unwrap();

    let out = run_vh(root, &["--format", "json", "run", "exec_helpers"], &[]);
    assert_ok(&out, "vh run exec_helpers");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let outputs = &json["tasks"][0]["outputs"];
    let canon_subwork = std::fs::canonicalize(root.join("subwork")).unwrap();
    let canon_nested = std::fs::canonicalize(&sub).unwrap();
    assert_eq!(
        outputs["syncOut"],
        format!(
            "{}|proj-ctx-ok|task-ctx-ok|live-ctx-ok",
            canon_subwork.display()
        )
    );
    assert_eq!(outputs["nestedCwd"], canon_nested.display().to_string());
    assert_eq!(outputs["runOk"], "true");
    assert_eq!(outputs["spawned"], "streamed-ok");
}

#[test]
fn e2e_vael_db_and_migrate_task() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mig_dir = root.join("migrations");
    std::fs::create_dir_all(&mig_dir).unwrap();
    std::fs::write(
        mig_dir.join("0001_init.up.sql"),
        "CREATE TABLE tasks_log (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL);\n",
    )
    .unwrap();
    std::fs::write(
        mig_dir.join("0001_init.down.sql"),
        "DROP TABLE tasks_log;\n",
    )
    .unwrap();

    std::fs::write(
        root.join("vaelenv.ts"),
        r#"
import { openSqlite } from "vael:db";
import { up } from "vael:db/migrate";
import { task } from "vael:tasks";

task("db_job", {
  async run() {
    const db = await openSqlite("state.db");
    const apply = await up(db, "migrations");
    await db.transaction(async (tx) => {
      await tx.insertInto("tasks_log").values([{ label: "alpha" }, { label: "beta" }]).execute();
    });
    const rows = await db.from("tasks_log").select("label").all();
    await db.close();
    return {
      applied: String(apply.appliedCount),
      labels: rows.map((r) => String(r.label)).join(","),
    };
  },
});
"#,
    )
    .unwrap();

    let out = run_vh(root, &["--format", "json", "run", "db_job"], &[]);
    assert_ok(&out, "vh run db_job");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let outputs = &json["tasks"][0]["outputs"];
    assert_eq!(outputs["applied"], "1");
    assert_eq!(outputs["labels"], "alpha,beta");
}

#[allow(clippy::too_many_lines)]
#[test]
fn e2e_direct_input_flags_selection_positionals_jobs_and_input_env_vars() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("vaelenv.ts"),
        r#"
import { task, job, getInput } from "vael:tasks";
import { writeTextFile } from "vael:fs";

task("deploy", {
  desc: "Deploy with direct flags and INPUT_* env injection",
  inputs: {
    targetRegion: {
      type: "string",
      short: "t",
      required: true,
      desc: "Cloud region",
    },
    env: {
      type: "string",
      default: "staging",
      selection: ["dev", "staging", "prod"],
      desc: "Environment",
    },
    dry_run: {
      type: "bool",
      default: false,
      desc: "Preview changes",
    },
    tag: {
      type: "string",
      repeatable: true,
      desc: "Metadata tags",
    },
  },
  run(ctx) {
    return {
      env: getInput("env") ?? "",
      region: ctx.getInput("targetRegion") ?? "",
      dry: ctx.getInput("dry_run") ?? "",
      tags: ctx.getInput("tag") ?? "",
      envRegion: ctx.env.get("INPUT_TARGET_REGION") ?? "",
      envName: ctx.env.get("INPUT_ENV") ?? "",
      envDry: ctx.env.get("INPUT_DRY_RUN") ?? "",
      envTag: ctx.env.get("INPUT_TAG") ?? "",
      args: ctx.args.join(","),
    };
  },
});

task("portable_env", {
  desc: "Verify automatic INPUT_* env vars inside portable runner",
  inputs: {
    serviceName: { type: "string", position: 0, required: true, desc: "Service name" },
    no_restore: { type: "bool", default: false, desc: "Skip restore" },
  },
  use: "portable",
  run: 'echo "$INPUT_SERVICE_NAME:$INPUT_NO_RESTORE:$1" > portable-input.txt',
});

job("release", {
  desc: "Release job with top-level inputs",
  inputs: {
    channel: { type: "string", selection: ["alpha", "beta", "stable"], default: "beta" },
    publish_notes: { type: "bool", default: true },
  },
  steps: [
    {
      id: "emit",
      run(ctx) {
        writeTextFile(
          "job-release.txt",
          `${ctx.inputs.channel}|${ctx.inputs.publish_notes}|${ctx.env.get("INPUT_CHANNEL")}|${ctx.env.get("INPUT_PUBLISH_NOTES")}`,
        );
      },
    },
  ],
});
"#,
    )
    .unwrap();

    // 1. Direct shorthand `--target-region prod-us --env prod --dry-run --tag a --tag b -- --raw`
    let direct = run_vh(
        root,
        &[
            "--format",
            "json",
            "deploy",
            "--target-region",
            "prod-us",
            "--env",
            "prod",
            "--dry-run",
            "--tag",
            "v1",
            "--tag=hotfix",
            "--",
            "--extra-arg",
        ],
        &[],
    );
    assert_ok(&direct, "direct flags on vh deploy");
    let d_json: serde_json::Value = serde_json::from_slice(&direct.stdout).unwrap();
    let d_out = &d_json["tasks"][0]["outputs"];
    assert_eq!(d_out["env"], "prod");
    assert_eq!(d_out["region"], "prod-us");
    assert_eq!(d_out["dry"], "true");
    assert_eq!(d_out["tags"], r#"["v1","hotfix"]"#);
    assert_eq!(d_out["envRegion"], "prod-us");
    assert_eq!(d_out["envName"], "prod");
    assert_eq!(d_out["envDry"], "true");
    assert_eq!(d_out["envTag"], r#"["v1","hotfix"]"#);
    assert_eq!(d_out["args"], "--extra-arg");

    // 2. `vh run deploy` with short flag `-t`, `--no-dry-run` boolean negation, and `--env=dev`.
    let neg = run_vh(
        root,
        &[
            "run",
            "deploy",
            "-t",
            "eu-west",
            "--env=dev",
            "--no-dry-run",
            "--format",
            "json",
        ],
        &[],
    );
    assert_ok(&neg, "vh run deploy -t --no-dry-run");
    let n_json: serde_json::Value = serde_json::from_slice(&neg.stdout).unwrap();
    let n_out = &n_json["tasks"][0]["outputs"];
    assert_eq!(n_out["region"], "eu-west");
    assert_eq!(n_out["env"], "dev");
    assert_eq!(n_out["dry"], "false");
    assert_eq!(n_out["envDry"], "false");

    // 3. Selection validation rejects unlisted choice with VH202.
    let bad_choice = run_vh(root, &["deploy", "-t", "us", "--env", "canary"], &[]);
    assert!(!bad_choice.status.success());
    assert!(
        String::from_utf8_lossy(&bad_choice.stderr).contains("VH202"),
        "{}",
        String::from_utf8_lossy(&bad_choice.stderr)
    );

    // 4. Unknown flag before `--` is rejected when task declares parameters.
    let unknown_flag = run_vh(root, &["deploy", "-t", "us", "--bogus"], &[]);
    assert!(!unknown_flag.status.success());
    assert!(
        String::from_utf8_lossy(&unknown_flag.stderr).contains("VH202"),
        "{}",
        String::from_utf8_lossy(&unknown_flag.stderr)
    );

    // 5. Positional input (`position: 0`) + `--no-restore` boolean + `INPUT_*` in portable script + `--` passthrough.
    let pos_res = run_vh(
        root,
        &["portable_env", "billing-api", "--no-restore", "--", "arg1"],
        &[],
    );
    assert_ok(&pos_res, "positional input + portable INPUT_*");
    assert_eq!(
        std::fs::read_to_string(root.join("portable-input.txt"))
            .unwrap()
            .trim(),
        "billing-api:true:arg1"
    );

    // 6. Rich help output shows CLI flags, choices, and env vars for both tasks and jobs.
    let task_help = run_vh(root, &["deploy", "--help"], &[]);
    assert_ok(&task_help, "deploy --help");
    let th_out = String::from_utf8_lossy(&task_help.stdout);
    assert!(th_out.contains("--target-region"), "{th_out}");
    assert!(th_out.contains("--no-dry-run"), "{th_out}");
    assert!(th_out.contains("choices=dev|staging|prod"), "{th_out}");
    assert!(th_out.contains("[env: INPUT_TARGET_REGION]"), "{th_out}");

    let job_help = run_vh(root, &["job", "run", "release", "--help"], &[]);
    assert_ok(&job_help, "job run release --help");
    let jh_out = String::from_utf8_lossy(&job_help.stdout);
    assert!(jh_out.contains("--channel"), "{jh_out}");
    assert!(jh_out.contains("--no-publish-notes"), "{jh_out}");

    // 7. Job-level inputs via direct CLI flags (`vh job run release --channel stable --no-publish-notes`).
    let job_res = run_vh(
        root,
        &[
            "job",
            "run",
            "release",
            "--channel",
            "stable",
            "--no-publish-notes",
        ],
        &[],
    );
    assert_ok(&job_res, "job run with direct flags");
    assert_eq!(
        std::fs::read_to_string(root.join("job-release.txt")).unwrap(),
        "stable|false|stable|false"
    );
}

/// Outer watchdog job retained by the test through its liveness assertions.
/// Dropping it (normal end, assertion failure, or panic unwind) terminates the
/// job, so `vh` and any descendant it failed to clean up cannot outlive the
/// test; process-wrap's std job has no kill-on-close flag, hence the explicit
/// Drop-termination guard. The job-empty `try_wait` semantics also mean the
/// watchdog only reports completion once descendants are gone too.
#[cfg(windows)]
struct OuterJobGuard(Box<dyn process_wrap::std::ChildWrapper>);

#[cfg(windows)]
impl Drop for OuterJobGuard {
    fn drop(&mut self) {
        let _ = process_wrap::std::ChildWrapper::start_kill(&mut *self.0);
        // Bounded reap: never block indefinitely in a destructor (the watchdog
        // panic path unwinds through here).
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match process_wrap::std::ChildWrapper::try_wait(&mut *self.0) {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
}

/// Runs `vh` like `run_vh` but with file-backed output (no pipe-EOF dependency
/// after leader exit) inside an outer job, behind a bounded watchdog: if the
/// job has not emptied within 15s the test panics and the guard's drop
/// terminates the job during unwind.
#[cfg(windows)]
fn run_vh_watchdog(dir: &Path, args: &[&str]) -> (Output, OuterJobGuard) {
    use process_wrap::std::{CommandWrap, JobObject};

    let xdg = dir.join(".xdg");
    let config_dir = xdg.join("config");
    let data_dir = xdg.join("data");
    let cache_dir = xdg.join("cache");
    let state_dir = xdg.join("state");
    for p in [&config_dir, &data_dir, &cache_dir, &state_dir] {
        std::fs::create_dir_all(p).unwrap();
    }
    let stdout_path = dir.join("vh-watchdog-stdout.log");
    let stderr_path = dir.join("vh-watchdog-stderr.log");
    let stdout_file = std::fs::File::create(&stdout_path).unwrap();
    let stderr_file = std::fs::File::create(&stderr_path).unwrap();
    let mut cmd = Command::new(vh_bin());
    cmd.current_dir(dir)
        .args(args)
        .env("VAELHEARTH_CONFIG_HOME", &config_dir)
        .env("VAELHEARTH_DATA_HOME", &data_dir)
        .env("VAELHEARTH_CACHE_HOME", &cache_dir)
        .env("VAELHEARTH_STATE_HOME", &state_dir)
        .stdout(std::process::Stdio::from(stdout_file))
        .stderr(std::process::Stdio::from(stderr_file));
    let mut wrapped = CommandWrap::from(cmd);
    wrapped.wrap(JobObject);
    let spawned = wrapped.spawn().expect("spawn vh under watchdog job");
    let mut guard = OuterJobGuard(spawned);
    let deadline = Instant::now() + std::time::Duration::from_secs(15);
    let status = loop {
        if let Some(status) = guard.0.try_wait().expect("watchdog poll") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "watchdog: vh job did not empty within 15s"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    let output = Output {
        status,
        stdout: std::fs::read(&stdout_path).unwrap(),
        stderr: std::fs::read(&stderr_path).unwrap(),
    };
    (output, guard)
}

/// Derives the witness path for a pid handshake file (`grandchild.pid` ->
/// `grandchild.witness`). The descendant locks this file exclusively before
/// writing its pid and holds it until process death (the OS releases the lock
/// on exit; no explicit unlock), so lock acquisition by the test is
/// exact-descendant death proof tied to the held file — immune to pid reuse
/// and to slow probe-process startup.
#[cfg(windows)]
fn witness_path(pid_path: &Path) -> PathBuf {
    pid_path.with_extension("witness")
}

/// Reports whether the descendant still holds the witness lock. A missing
/// witness file or any probe I/O error panics — never treated as dead.
#[cfg(windows)]
fn witness_alive(witness: &Path) -> bool {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(witness)
        .expect("open witness file");
    match file.try_lock() {
        Ok(()) => false,
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(err)) => {
            panic!("witness probe failed for {}: {err}", witness.display())
        }
    }
}

/// Asserts the witness lock is free (the descendant has exited), polling
/// briefly for the OS to release it.
#[cfg(windows)]
fn assert_witness_dead(witness: &Path) {
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if !witness_alive(witness) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "descendant still holds witness lock at {} after termination",
            witness.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Deterministic descendant fixture entry, run by re-invoking this test binary
/// (`current_exe --exact descendant_helper_entry --ignored --nocapture --
/// <role args>`): no shipped fixture binary exists. The entry exits the process
/// directly so libtest prints no epilogue. Banner lines pass through as
/// ordinary output; public assertions key on specific markers/JSON substrings,
/// so banners cannot false-pass them. Stdout/stderr stay inherited and hold
/// the supervised pipes open until the descendant exits.
#[cfg(windows)]
#[test]
#[ignore = "descendant fixture helper: spawn via current_exe with --exact descendant_helper_entry --ignored --nocapture -- <role args>"]
fn descendant_helper_entry() {
    let argv: Vec<String> = std::env::args().collect();
    let Some(sep) = argv.iter().position(|arg| arg == "--") else {
        return;
    };
    let custom = &argv[sep + 1..];
    if custom.is_empty() {
        return;
    }
    std::process::exit(descendant_helper_main(custom));
}

#[cfg(windows)]
#[allow(clippy::zombie_processes)] // leader-exits-first intentionally leaves the descendant running
#[cfg(windows)]
fn descendant_write_pid_file(path: &Path) {
    use std::io::Write as _;

    let mut file = std::fs::File::create(path).expect("create pid file");
    let _ = writeln!(file, "{}", std::process::id());
    let _ = file.sync_all();
}

/// Creates the witness file and locks it exclusively; the returned handle is
/// held until this process dies, releasing the lock.
#[cfg(windows)]
fn descendant_lock_witness(path: &Path) -> std::fs::File {
    let file = std::fs::File::create(path).expect("create witness file");
    file.try_lock().expect("descendant witness lock");
    file
}

#[cfg(windows)]
fn descendant_wait_pid_handshake(path: &Path) -> bool {
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.trim().parse::<u32>().is_ok()
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Emits the ordered workflow proof sequence on stdout: mask, secret,
/// set-output, a real `VH_OUTPUT` command-file append, then the marker —
/// all flushed, so same-stream reader interpretation is ordered.
#[cfg(windows)]
fn emit_workflow_lines() {
    use std::io::Write as _;

    let mut stdout = std::io::stdout().lock();
    for line in [
        "::add-mask::queued-secret",
        "queued-secret",
        "::set-output name=early::yes",
    ] {
        let _ = writeln!(stdout, "{line}");
        let _ = stdout.flush();
    }
    drop(stdout);
    if let Ok(vh_output) = std::env::var("VH_OUTPUT") {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&vh_output)
            .expect("open VH_OUTPUT");
        let _ = writeln!(file, "FILE_OUT=fromfile");
        let _ = file.sync_all();
    }
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "pre-cutoff-marker");
    let _ = stdout.flush();
}

/// Spawns the descendant role with inherited stdout/stderr (the pipes the
/// supervisor captures); the descendant locks its witness and writes the pid
/// handshake itself.
#[cfg(windows)]
#[cfg(windows)]
fn spawn_descendant_helper(
    pid_arg: &str,
    witness_arg: &str,
    seconds_arg: &str,
) -> std::process::Child {
    let exe = std::env::current_exe().expect("current exe");
    Command::new(exe)
        .args([
            "--exact",
            "descendant_helper_entry",
            "--ignored",
            "--nocapture",
            "--",
            "descendant",
            pid_arg,
            witness_arg,
            seconds_arg,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .expect("spawn descendant helper")
}

#[cfg(windows)]
#[allow(clippy::zombie_processes)] // leader-exits-first intentionally leaves the descendant running
fn emit_and_descend_main(args: &[String]) -> i32 {
    emit_workflow_lines();
    let mut descendant = spawn_descendant_helper(&args[1], &args[2], &args[4]);
    if !descendant_wait_pid_handshake(Path::new(&args[1])) {
        let _ = descendant.kill();
        return 2;
    }
    match args[3].as_str() {
        "wait-ready" => descendant
            .wait()
            .map_or(1, |status| status.code().unwrap_or(1)),
        "leader-exits-first" => 0,
        _ => 2,
    }
}

#[cfg(windows)]
#[allow(clippy::zombie_processes)] // handshake-failure paths kill but do not wait; descendant outlives leader by design
fn cell_main(args: &[String]) -> i32 {
    if std::env::var("MATRIX_V").is_ok_and(|value| value == "fail") {
        // Synchronised fail-fast trigger: fail only after the slow cell's
        // descendant handshake is visible, then ~1s later.
        if !descendant_wait_pid_handshake(Path::new(&args[1])) {
            return 2;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        1
    } else {
        emit_workflow_lines();
        let mut descendant = spawn_descendant_helper(&args[1], &args[2], &args[3]);
        if !descendant_wait_pid_handshake(Path::new(&args[1])) {
            let _ = descendant.kill();
            return 2;
        }
        descendant
            .wait()
            .map_or(1, |status| status.code().unwrap_or(1))
    }
}

#[cfg(windows)]
#[allow(clippy::zombie_processes)] // leader-exits-first intentionally leaves the descendant running
fn descendant_helper_main(args: &[String]) -> i32 {
    use std::io::Write as _;

    match args.first().map(String::as_str) {
        Some("descendant") if args.len() == 4 => {
            let Ok(seconds) = args[3].parse::<u64>() else {
                return 2;
            };
            let _witness = descendant_lock_witness(Path::new(&args[2]));
            descendant_write_pid_file(Path::new(&args[1]));
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(stdout, "descendant-ready {}", std::process::id());
            let _ = stdout.flush();
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "descendant-ready-stderr {}", std::process::id());
            let _ = stderr.flush();
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            0
        }
        Some("parent") if args.len() == 4 => {
            let Ok(_seconds) = args[3].parse::<u64>() else {
                return 2;
            };
            let pid_file = Path::new(&args[1]);
            let witness_file = pid_file.with_extension("witness");
            let witness_arg = witness_file.to_str().expect("witness path utf8");
            let mut descendant = spawn_descendant_helper(&args[1], witness_arg, &args[3]);
            if !descendant_wait_pid_handshake(pid_file) {
                let _ = descendant.kill();
                return 2;
            }
            match args[2].as_str() {
                "wait-ready" => descendant
                    .wait()
                    .map_or(1, |status| status.code().unwrap_or(1)),
                "leader-exits-first" => 0,
                _ => 2,
            }
        }
        Some("emit-block") if args.len() == 4 => {
            let Ok(seconds) = args[3].parse::<u64>() else {
                return 2;
            };
            let _witness = descendant_lock_witness(Path::new(&args[2]));
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(stdout, "::add-mask::early-secret");
            let _ = writeln!(stdout, "early-secret");
            let _ = writeln!(stdout, "accepted-line");
            let _ = writeln!(stdout, "::add-mask::queued-secret");
            let _ = stdout.flush();
            drop(stdout);
            // Pid handshake only after the lines are flushed: observers
            // polling the pid file know the bytes are already in the pipe.
            descendant_write_pid_file(Path::new(&args[1]));
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            0
        }
        Some("emit-only") if args.len() == 1 => {
            emit_workflow_lines();
            0
        }
        Some("emit-and-descend") if args.len() == 5 => emit_and_descend_main(args),
        Some("cell") if args.len() == 4 => cell_main(args),
        Some("touch") if args.len() == 2 => match std::fs::File::create(&args[1]) {
            Ok(_) => 0,
            Err(_) => 2,
        },
        _ => 2,
    }
}

/// Polls for the descendant pid handshake, asserting the witness is held live
/// at readiness, and returns the observation instant. Bounded: panics if the
/// handshake never appears within 15s.
#[cfg(windows)]
fn wait_for_descendant_ready(pid_path: &Path) -> Instant {
    let deadline = Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if let Ok(text) = std::fs::read_to_string(pid_path)
            && text.trim().parse::<u32>().is_ok()
        {
            assert!(
                witness_alive(&witness_path(pid_path)),
                "descendant must hold its witness lock at readiness"
            );
            return Instant::now();
        }
        assert!(
            Instant::now() < deadline,
            "descendant readiness (pid file) was never observed"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// Regression (public task path, Windows): the leader exits immediately while its
/// native-fixture descendant keeps the captured pipes open. The task deadline must
/// stay armed through stream EOF and terminate the descendant. This asserts the
/// timeout-specific JSON outcome (not just any failure), the grandchild pid
/// readiness handshake, and descendant liveness, behind a bounded watchdog.
#[cfg(windows)]
#[test]
fn e2e_timeout_leader_exit_descendant_terminated() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Native fixture via vh raw argv (no shell, no PowerShell startup): the
    // helper leader emits the ordered workflow lines + VH_OUTPUT append +
    // marker itself, then spawns the descendant (inherited stdout/stderr,
    // witness-locked, own pid handshake) and exits. Libtest banner lines from
    // the re-invoked fixture pass through as ordinary output; assertions key
    // on specific markers/JSON substrings, so banners cannot false-pass them.
    let exe = std::env::current_exe().expect("current e2e test exe");
    let exe_arg = exe.to_string_lossy().replace('\\', "/");
    std::fs::write(
        root.join("vaelenv.yaml"),
        format!(
            r#"
format_version: 1
tasks:
  quick_leader:
    timeout: 3
    use: raw
    run: "\"{exe_arg}\" --exact descendant_helper_entry --ignored --nocapture -- emit-and-descend grandchild.pid grandchild.witness leader-exits-first 30"
  after:
    needs: [quick_leader]
    if: "always() && outputs.quick_leader.early == 'yes'"
    use: raw
    run: "\"{exe_arg}\" --exact descendant_helper_entry --ignored --nocapture -- touch after-ran.txt"
"#
        ),
    )
    .unwrap();

    let started = Instant::now();
    // Watchdog on its own thread so this thread can synchronise on the
    // descendant pid handshake and prove the witness is held live before the
    // deadline kills the tree; the guard is retained through assertions below.
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let watchdog_root = root.to_path_buf();
    std::thread::spawn(move || {
        let _ = result_tx.send(run_vh_watchdog(
            &watchdog_root,
            &["--format", "json", "run", "after"],
        ));
    });
    let pid_path = root.join("grandchild.pid");
    let _ready_at = wait_for_descendant_ready(&pid_path);
    let (timed, _job_guard) = result_rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("watchdog result for timeout case");
    let elapsed = started.elapsed();
    assert!(!timed.status.success(), "quick_leader must fail");
    let stdout = String::from_utf8_lossy(&timed.stdout);
    assert!(
        stdout.contains("\"outcome\": \"timed_out\""),
        "expected timeout outcome, got: {stdout}"
    );
    assert!(
        stdout.contains("\"exit_code\": 124"),
        "expected timeout exit code 124, got: {stdout}"
    );
    // Incomplete capture (revoked at the deadline): the queued mask registered
    // before revocation still scrubs the later secret line, while stream
    // effects and command-file effects are suppressed from the report.
    assert!(
        !stdout.contains("queued-secret"),
        "registered mask must scrub the secret line: {stdout}"
    );
    assert!(
        !stdout.contains("early"),
        "stream effects must be suppressed on incomplete capture: {stdout}"
    );
    assert!(
        !stdout.contains("fromfile"),
        "command-file effects must be suppressed on incomplete capture: {stdout}"
    );
    // Positive controls: the scrubbed secret line was actually delivered before
    // revocation, and the descendant actually started (its stderr handshake
    // line is in the watchdog stderr file, not the JSON stdout).
    assert!(
        stdout.contains("[REDACTED]"),
        "pre-revocation scrubbed output must appear: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&timed.stderr);
    assert!(
        stderr.contains("descendant-ready-stderr"),
        "descendant must have started before cutoff: {stderr}"
    );
    // Ordered in-action proof: the marker is emitted on the same stdout stream
    // AFTER the set-output line and the command-file write, so its delivery
    // proves both were already interpreted/written before cutoff.
    assert!(
        stdout.contains("pre-cutoff-marker"),
        "pre-cutoff marker must be delivered: {stdout}"
    );
    // Follow-up consumer: with suppressed outputs the dependent task is skipped.
    assert!(
        stdout.contains("\"outcome\": \"skipped\""),
        "after must be skipped with suppressed outputs: {stdout}"
    );
    assert!(
        !root.join("after-ran.txt").exists(),
        "after must not run on suppressed outputs"
    );
    assert!(
        elapsed >= std::time::Duration::from_secs(2),
        "timeout fired suspiciously early (startup failure?): {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "leader-exit drain took too long: {elapsed:?}"
    );

    // Readiness handshake: the descendant pid was recorded before the deadline.
    let pid_text = std::fs::read_to_string(root.join("grandchild.pid"))
        .expect("grandchild pid file (readiness handshake)");
    let _pid: u32 = pid_text.trim().parse().expect("grandchild pid");

    // Descendant liveness: the exact fixture descendant must be gone (its
    // witness lock is free), not merely pid-reuse-ambiguous process absence.
    assert_witness_dead(&witness_path(&root.join("grandchild.pid")));
}

/// Regression (public job path, Windows): fail-fast matrix cancellation. The
/// `fail` cell fails after ~2s; the `slow` cell (native fixture descendant
/// holding the pipes, early set-output + command-file effects) must be
/// cancelled promptly, its descendant terminated, and its incomplete-capture
/// effects suppressed. Behind the same bounded watchdog/job guard as above.
#[cfg(windows)]
#[test]
fn e2e_cancellation_suppresses_incomplete_capture() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let exe = std::env::current_exe().expect("current e2e test exe");
    let exe_arg = exe.to_string_lossy().replace('\\', "/");
    std::fs::write(
        root.join("vaelenv.yaml"),
        format!(
            r#"
format_version: 1
jobs:
  cells:
    strategy:
      fail-fast: true
      max-parallel: 2
      matrix:
        v: [fail, slow]
    steps:
      - use: raw
        run: "\"{exe_arg}\" --exact descendant_helper_entry --ignored --nocapture -- cell grandchild.pid grandchild.witness 30"
"#
        ),
    )
    .unwrap();

    // The watchdog runs on its own thread so this thread can synchronise on
    // the slow cell's readiness handshake and measure cancellation latency
    // from readiness, separately from startup and from the liveness probes
    // below. The fail cell only fails after the pid file appears (plus its
    // ~1s ping), so cancellation cannot fire before the slow cell is ready.
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let watchdog_root = root.to_path_buf();
    std::thread::spawn(move || {
        let _ = result_tx.send(run_vh_watchdog(
            &watchdog_root,
            &["--format", "json", "job", "run", "cells"],
        ));
    });
    let pid_path = root.join("grandchild.pid");
    let ready_at = wait_for_descendant_ready(&pid_path);
    let (timed, _job_guard) = result_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("cancellation did not complete within 10s of readiness");
    let cancel_latency = ready_at.elapsed();
    assert!(!timed.status.success(), "cells must fail");
    let stdout = String::from_utf8_lossy(&timed.stdout);
    assert!(
        stdout.contains("\"outcome\": \"cancelled\""),
        "expected cancelled outcome for the slow cell, got: {stdout}"
    );
    assert!(
        !stdout.contains("fromfile"),
        "command-file effects must be suppressed on cancellation: {stdout}"
    );
    assert!(
        !stdout.contains("early"),
        "stream effects must be suppressed on cancellation: {stdout}"
    );
    // Ordered in-action proof: marker on the same stdout stream after the
    // set-output line and command-file write was delivered before cutoff.
    assert!(
        stdout.contains("pre-cutoff-marker"),
        "pre-cutoff marker must be delivered: {stdout}"
    );
    // Positive control: the slow cell's descendant actually started before the
    // fail-fast cancellation (its stderr handshake line is in the stderr file).
    let stderr = String::from_utf8_lossy(&timed.stderr);
    assert!(
        stderr.contains("descendant-ready-stderr"),
        "slow descendant must have started before cutoff: {stderr}"
    );
    // Cancellation latency is measured from readiness (above), excluding
    // startup and the PID probes below. The fail cell pings for ~1s after
    // readiness before failing, so completion cannot be near-instant either.
    assert!(
        cancel_latency >= std::time::Duration::from_millis(500),
        "cancellation fired suspiciously early after readiness: {cancel_latency:?}"
    );
    assert!(
        cancel_latency < std::time::Duration::from_secs(10),
        "cancellation took too long after readiness: {cancel_latency:?}"
    );

    let pid_text = std::fs::read_to_string(root.join("grandchild.pid"))
        .expect("grandchild pid file (readiness handshake)");
    let _pid: u32 = pid_text.trim().parse().expect("grandchild pid");
    assert_witness_dead(&witness_path(&root.join("grandchild.pid")));
}

/// Matched normal-success control for the timeout/cancellation suppression
/// tests: the same mask/set-output/command-file commands, without revocation,
/// must ingest demonstrably (scrubbed secret line delivered, early output and
/// `FILE_OUT` present in the JSON report). The suppression assertions in the
/// timeout test are only meaningful against this control.
#[cfg(windows)]
#[test]
fn e2e_success_stream_and_file_effects_ingested() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Identical native-helper transport to the matched timeout/cancellation
    // tests (raw argv, no shell): the helper writes the mask/set-output lines,
    // appends to the real VH_OUTPUT command file, then the ordered marker.
    let exe = std::env::current_exe().expect("current e2e test exe");
    let exe_arg = exe.to_string_lossy().replace('\\', "/");
    std::fs::write(
        root.join("vaelenv.yaml"),
        format!(
            r#"
format_version: 1
tasks:
  quick_success:
    use: raw
    run: "\"{exe_arg}\" --exact descendant_helper_entry --ignored --nocapture -- emit-only"
"#
        ),
    )
    .unwrap();

    let (out, _job_guard) = run_vh_watchdog(root, &["--format", "json", "run", "quick_success"]);
    assert_ok(&out, "quick_success");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"outcome\": \"succeeded\""),
        "expected success outcome, got: {stdout}"
    );
    assert!(
        stdout.contains("[REDACTED]"),
        "scrubbed secret line must be delivered: {stdout}"
    );
    assert!(
        !stdout.contains("queued-secret"),
        "secret must never appear in plaintext: {stdout}"
    );
    assert!(
        stdout.contains("\"early\": \"yes\""),
        "stream set-output must ingest on success: {stdout}"
    );
    assert!(
        stdout.contains("\"FILE_OUT\": \"fromfile\""),
        "command-file output must ingest on success: {stdout}"
    );
    assert!(
        stdout.contains("pre-cutoff-marker"),
        "ordered marker must be delivered on success: {stdout}"
    );
}
