use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

fn run_vh(cwd: &Path, data: &Path, args: &[&str]) -> Output {
    Command::new(vh_bin())
        .current_dir(cwd)
        .env("VAELHEARTH_DATA_HOME", data)
        .args(args)
        .output()
        .unwrap()
}

fn create_tool_archive(
    dir: &Path,
    filename: &str,
    bin_name: &str,
    output_msg: &str,
) -> (PathBuf, String) {
    let archive_path = dir.join(filename);
    let file = std::fs::File::create(&archive_path).unwrap();
    let enc = GzEncoder::new(file, Compression::default());
    let mut builder = tar::Builder::new(enc);

    let script = format!("#!/bin/sh\necho {output_msg}\n");
    let mut header = tar::Header::new_gnu();
    header.set_size(script.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, bin_name, script.as_bytes())
        .unwrap();
    builder.finish().unwrap();
    let enc = builder.into_inner().unwrap();
    enc.finish().unwrap();

    let bytes = std::fs::read(&archive_path).unwrap();
    let sha = hex::encode(Sha256::digest(&bytes));
    (archive_path, sha)
}

#[test]
fn cli_tool_lifecycle_verification_receipts_and_runtime_list() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (archive, sha) = create_tool_archive(
        dir.path(),
        "greeter.tar.gz",
        "greeter",
        "hello-from-greeter",
    );

    let manifest = format!(
        r#"
format_version: 1
tools:
  - id: greeter
    version: 1.2.3
    url: "{}"
    sha256: "{}"
    binaries: ["greeter"]
"#,
        archive.display(),
        sha
    );
    std::fs::write(dir.path().join("vaelenv.yaml"), manifest).unwrap();

    // Receiptless directory in VAELHEARTH_DATA_HOME/tools must stay invisible.
    let rogue_bin = data.path().join("tools/rogue/9.9.9/bin");
    std::fs::create_dir_all(&rogue_bin).unwrap();
    let rogue_exe = rogue_bin.join("rogue");
    std::fs::write(&rogue_exe, "#!/bin/sh\necho rogue\n").unwrap();
    std::fs::set_permissions(&rogue_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

    let list_before = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "tool", "list"],
    );
    assert!(list_before.status.success());
    let before_json: Vec<serde_json::Value> = serde_json::from_slice(&list_before.stdout).unwrap();
    assert!(
        before_json.is_empty(),
        "receiptless directory must stay invisible"
    );

    let plan = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "tool", "plan"],
    );
    assert!(plan.status.success());
    let plan_json: Vec<serde_json::Value> = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_json[0]["id"], "greeter");
    assert_eq!(plan_json[0]["installed"], false);

    let lock = run_vh(dir.path(), data.path(), &["tool", "lock"]);
    assert!(lock.status.success(), "lock failed: {lock:?}");
    assert!(dir.path().join("vaelenv.lock").is_file());

    let install = run_vh(dir.path(), data.path(), &["tool", "install", "--locked"]);
    assert!(install.status.success(), "install failed: {install:?}");

    let verify = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "tool", "verify"],
    );
    assert!(verify.status.success());
    let verify_json: Vec<serde_json::Value> = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(verify_json[0]["ok"], true);

    let which = run_vh(dir.path(), data.path(), &["tool", "which", "greeter"]);
    assert!(which.status.success());
    assert!(String::from_utf8_lossy(&which.stdout).contains("greeter"));

    let where_out = run_vh(dir.path(), data.path(), &["tool", "where", "greeter"]);
    assert!(where_out.status.success());
    assert!(String::from_utf8_lossy(&where_out.stdout).contains("1.2.3"));

    let exec_out = run_vh(dir.path(), data.path(), &["exec", "--", "greeter"]);
    assert!(exec_out.status.success(), "exec failed: {exec_out:?}");
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout).trim(),
        "hello-from-greeter"
    );

    assert!(
        run_vh(dir.path(), data.path(), &["tool", "remove", "greeter"])
            .status
            .success()
    );

    let cleanup_out = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "tool", "cleanup"],
    );
    assert!(cleanup_out.status.success());
    let cleanup_json: serde_json::Value = serde_json::from_slice(&cleanup_out.stdout).unwrap();
    assert_eq!(cleanup_json["removed"], 1);
    assert!(!rogue_bin.exists());

    let rt = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "runtime", "list"],
    );
    assert!(rt.status.success());
    let rt_json: Vec<serde_json::Value> = serde_json::from_slice(&rt.stdout).unwrap();
    assert!(rt_json.iter().any(|r| r["name"] == "rust"));
}

#[test]
fn sha256_mismatch_rejects_without_leaving_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (archive, _) = create_tool_archive(dir.path(), "bad.tar.gz", "mybin", "bad");

    let bad_manifest = format!(
        r#"
format_version: 1
tools:
  - id: mybin
    version: 0.1.0
    url: "{}"
    sha256: "0000000000000000000000000000000000000000000000000000000000000000"
    binaries: ["mybin"]
"#,
        archive.display()
    );
    std::fs::write(dir.path().join("vaelenv.yaml"), bad_manifest).unwrap();

    let bad_install = run_vh(dir.path(), data.path(), &["tool", "install"]);
    assert!(!bad_install.status.success(), "mismatched sha256 must fail");

    let list_after_bad = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "tool", "list"],
    );
    let list_json: Vec<serde_json::Value> = serde_json::from_slice(&list_after_bad.stdout).unwrap();
    assert!(
        list_json.is_empty(),
        "failed install must not leave a receipt"
    );
}

#[test]
fn in_task_vael_tools_and_self_use_install_and_activate() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (archive, sha) = create_tool_archive(dir.path(), "mybin.tar.gz", "mybin", "ok-from-vaeljs");

    let manifest = format!(
        r#"
format_version: 1
tasks:
  use:
    use: exec
    run: "echo shadowed"
  js_install:
    use: vaeljs
    run: |
      import {{ ensureTool, whichTool }} from "vael:tools";
      import {{ execSync }} from "vael:exec";
      import {{ writeTextFile }} from "vael:fs";
      const status = ensureTool({{
        id: "mybin",
        version: "0.2.0",
        url: "{}",
        sha256: "{}",
        binaries: ["mybin"],
      }});
      const resolved = whichTool("mybin");
      if (!status.installed || !resolved) {{
        throw new Error("ensureTool did not install mybin");
      }}
      const out = execSync([resolved]);
      writeTextFile("tool-out.txt", out.text().trim());
"#,
        archive.display(),
        sha
    );
    std::fs::write(dir.path().join("vaelenv.yaml"), manifest).unwrap();

    let task_out = run_vh(dir.path(), data.path(), &["run", "js_install"]);
    assert!(task_out.status.success(), "js_install failed: {task_out:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("tool-out.txt")).unwrap(),
        "ok-from-vaeljs"
    );

    let archive_str = archive.display().to_string();
    let self_use = run_vh(
        dir.path(),
        data.path(),
        &[
            "self",
            "use",
            "selfbin",
            "--version",
            "1.0.0",
            "--url",
            &archive_str,
            "--sha256",
            &sha,
            "--bin",
            "mybin",
        ],
    );
    assert!(
        self_use.status.success(),
        "vh self use failed: {self_use:?}"
    );

    let list_out = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "tool", "list"],
    );
    let list_json: Vec<serde_json::Value> = serde_json::from_slice(&list_out.stdout).unwrap();
    assert!(list_json.iter().any(|t| t["id"] == "selfbin"));
}
