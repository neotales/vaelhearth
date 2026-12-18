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

/// Writes a single-member tar.gz tool archive and returns its path + sha256.
fn write_tool_archive(
    dir: &Path,
    filename: &str,
    member: &str,
    payload: &[u8],
) -> (PathBuf, String) {
    let archive_path = dir.join(filename);
    let file = std::fs::File::create(&archive_path).unwrap();
    let enc = GzEncoder::new(file, Compression::default());
    let mut builder = tar::Builder::new(enc);
    let mut header = tar::Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder.append_data(&mut header, member, payload).unwrap();
    builder.finish().unwrap();
    let enc = builder.into_inner().unwrap();
    enc.finish().unwrap();
    let bytes = std::fs::read(&archive_path).unwrap();
    let sha = hex::encode(Sha256::digest(&bytes));
    (archive_path, sha)
}

/// Compiles a tiny native fixture executable printing `output_msg` (the real
/// PE payload for Windows archives; rustc is available wherever cargo runs).
#[cfg(windows)]
fn compile_fixture_exe(dir: &Path, bin_name: &str, output_msg: &str) -> Vec<u8> {
    let src = dir.join(format!("{bin_name}-fixture.rs"));
    std::fs::write(
        &src,
        format!("fn main() {{ println!(\"{output_msg}\"); }}\n"),
    )
    .unwrap();
    let exe_path = dir.join(format!("{bin_name}.exe"));
    let status = Command::new("rustc")
        .arg(&src)
        .arg("-o")
        .arg(&exe_path)
        .status()
        .expect("rustc to compile the windows fixture exe");
    assert!(status.success(), "rustc fixture compile failed");
    std::fs::read(&exe_path).unwrap()
}

/// Asserts the persisted receipt for `id@version` records exactly `expected`
/// as its sole installed binary basename.
fn assert_receipt_binaries(data: &Path, id: &str, version: &str, expected: &str) {
    let receipt: serde_json::Value = serde_json::from_slice(
        &std::fs::read(data.join(format!("tools/{id}/{version}/receipt.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(receipt["binaries"], serde_json::json!([expected]));
}

fn create_tool_archive(
    dir: &Path,
    filename: &str,
    bin_name: &str,
    output_msg: &str,
) -> (PathBuf, String) {
    #[cfg(windows)]
    let (member, payload) = (
        format!("{bin_name}.exe"),
        compile_fixture_exe(dir, bin_name, output_msg),
    );
    #[cfg(not(windows))]
    let (member, payload) = (
        bin_name.to_owned(),
        format!("#!/bin/sh\necho {output_msg}\n").into_bytes(),
    );
    write_tool_archive(dir, filename, &member, &payload)
}

/// Asserts the pre-install lockfile pins the DECLARED selector (`greeter`) for
/// the greeter entry — not the installed basename, which only receipt-derived
/// upserts on applicable unlocked installs may record — and returns the lock
/// bytes so callers can prove a locked install leaves them unchanged.
fn assert_lock_pins_declared_selector(dir: &Path) -> Vec<u8> {
    let lock_bytes = std::fs::read(dir.join("vaelenv.lock")).unwrap();
    let lock_json: serde_json::Value = serde_json::from_slice(&lock_bytes).unwrap();
    let greeter_entry = lock_json["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|entry| entry["id"] == "greeter"))
        .expect("lock entry for greeter");
    assert_eq!(
        greeter_entry["binaries"],
        serde_json::json!(["greeter"]),
        "pre-install lock must pin the declared selector: {lock_json}"
    );
    lock_bytes
}

/// Asserts the persisted receipt records the actual installed basename
/// (greeter.exe on Windows for a bare declaration against a greeter.exe member,
/// greeter elsewhere), that `which` reports it, and that same-version
/// reinstall reuses the receipt with the tool staying callable. (The lockfile
/// is asserted separately at lock/install time: `tool lock` pins the declared
/// selector, and locked installs do not rewrite it.)
fn assert_greeter_installed_and_reusable(dir: &Path, data: &Path) {
    // Persisted receipt must record the actual installed basename:
    // greeter.exe on Windows (bare declaration, .exe member), greeter elsewhere.
    let expected_bin = if cfg!(windows) {
        "greeter.exe"
    } else {
        "greeter"
    };
    assert_receipt_binaries(data, "greeter", "1.2.3", expected_bin);

    let which = run_vh(dir, data, &["tool", "which", "greeter"]);
    assert!(which.status.success());
    let which_text = String::from_utf8_lossy(&which.stdout);
    assert!(
        which_text.contains(expected_bin),
        "which must report the installed basename: {which_text}"
    );
    #[cfg(windows)]
    assert!(
        which_text.trim().ends_with("greeter.exe"),
        "which path must end in greeter.exe: {which_text}"
    );

    let where_out = run_vh(dir, data, &["tool", "where", "greeter"]);
    assert!(where_out.status.success());
    assert!(String::from_utf8_lossy(&where_out.stdout).contains("1.2.3"));

    let exec_out = run_vh(dir, data, &["exec", "--", "greeter"]);
    assert!(exec_out.status.success(), "exec failed: {exec_out:?}");
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout).trim(),
        "hello-from-greeter"
    );

    // Same-version reinstall reuses the receipt: basename persists and the
    // tool stays callable without re-extraction. The manifest declares both
    // sha256 and url, so no receipt upsert rewrites the lockfile either.
    let lock_before_reinstall = std::fs::read(dir.join("vaelenv.lock")).unwrap();
    let reinstall = run_vh(dir, data, &["tool", "install"]);
    assert!(
        reinstall.status.success(),
        "reinstall failed: {reinstall:?}"
    );
    assert_eq!(
        std::fs::read(dir.join("vaelenv.lock")).unwrap(),
        lock_before_reinstall,
        "reinstall with declared sha256+url must not rewrite the lockfile"
    );
    assert_receipt_binaries(data, "greeter", "1.2.3", expected_bin);
    let exec_again = run_vh(dir, data, &["exec", "--", "greeter"]);
    assert!(
        exec_again.status.success(),
        "exec after reuse failed: {exec_again:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&exec_again.stdout).trim(),
        "hello-from-greeter"
    );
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
    url: {}
    sha256: "{}"
    binaries: ["greeter"]
"#,
        serde_json::to_string(&archive.display().to_string()).unwrap(),
        sha
    );
    std::fs::write(dir.path().join("vaelenv.yaml"), manifest).unwrap();

    // Receiptless directory in VAELHEARTH_DATA_HOME/tools must stay invisible.
    let rogue_bin = data.path().join("tools/rogue/9.9.9/bin");
    std::fs::create_dir_all(&rogue_bin).unwrap();
    let rogue_exe = rogue_bin.join("rogue");
    std::fs::write(&rogue_exe, "#!/bin/sh\necho rogue\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&rogue_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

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
    let lock_bytes_before_install = assert_lock_pins_declared_selector(dir.path());

    let install = run_vh(dir.path(), data.path(), &["tool", "install", "--locked"]);
    assert_eq!(
        std::fs::read(dir.path().join("vaelenv.lock")).unwrap(),
        lock_bytes_before_install,
        "locked install must not rewrite the lockfile"
    );
    assert!(install.status.success(), "install failed: {install:?}");

    let verify = run_vh(
        dir.path(),
        data.path(),
        &["--format", "json", "tool", "verify"],
    );
    assert!(verify.status.success());
    let verify_json: Vec<serde_json::Value> = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(verify_json[0]["ok"], true);

    assert_greeter_installed_and_reusable(dir.path(), data.path());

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
    url: {}
    sha256: "0000000000000000000000000000000000000000000000000000000000000000"
    binaries: ["mybin"]
"#,
        serde_json::to_string(&archive.display().to_string()).unwrap()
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
        url: {},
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
        serde_json::to_string(&archive.display().to_string()).unwrap(),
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

fn mock_github_release_payload(base: &str, archive_sha: &str) -> (String, String) {
    let assets: Vec<_> = [
        ("hello-2.1.0-x86_64-unknown-linux-gnu.tar.gz", "gnu.tar.gz"),
        (
            "hello-2.1.0-x86_64-unknown-linux-musl.tar.gz",
            "musl.tar.gz",
        ),
        (
            "hello-2.1.0-x86_64-unknown-linux-musl.tar.gz.sha256",
            "musl.tar.gz.sha256",
        ),
        (
            "hello-2.1.0-aarch64-unknown-linux-gnu.tar.gz",
            "arm-gnu.tar.gz",
        ),
        (
            "hello-2.1.0-aarch64-unknown-linux-musl.tar.gz",
            "arm-musl.tar.gz",
        ),
        (
            "hello-2.1.0-aarch64-unknown-linux-musl.tar.gz.sha256",
            "arm-musl.tar.gz.sha256",
        ),
        ("hello-2.1.0-x86_64-apple-darwin.tar.gz", "mac-intel.tar.gz"),
        (
            "hello-2.1.0-x86_64-apple-darwin.tar.gz.sha256",
            "mac-intel.tar.gz.sha256",
        ),
        ("hello-2.1.0-aarch64-apple-darwin.tar.gz", "mac.tar.gz"),
        (
            "hello-2.1.0-aarch64-apple-darwin.tar.gz.sha256",
            "mac.tar.gz.sha256",
        ),
        (
            "hello-2.1.0-x86_64-pc-windows-msvc.tar.gz",
            "win-x64.tar.gz",
        ),
        (
            "hello-2.1.0-x86_64-pc-windows-msvc.tar.gz.sha256",
            "win-x64.tar.gz.sha256",
        ),
        (
            "hello-2.1.0-aarch64-pc-windows-msvc.tar.gz",
            "win-arm64.tar.gz",
        ),
        (
            "hello-2.1.0-aarch64-pc-windows-msvc.tar.gz.sha256",
            "win-arm64.tar.gz.sha256",
        ),
    ]
    .into_iter()
    .map(|(name, file)| {
        serde_json::json!({
            "name": name,
            "browser_download_url": format!("{base}/download/{file}"),
        })
    })
    .collect();
    let release_json = serde_json::json!({
        "tag_name": "v2.1.0",
        "prerelease": false,
        "draft": false,
        "assets": assets,
    })
    .to_string();
    let mut sha_body = String::new();
    for name in [
        "hello-2.1.0-x86_64-unknown-linux-musl.tar.gz",
        "hello-2.1.0-aarch64-unknown-linux-musl.tar.gz",
        "hello-2.1.0-x86_64-apple-darwin.tar.gz",
        "hello-2.1.0-aarch64-apple-darwin.tar.gz",
        "hello-2.1.0-x86_64-pc-windows-msvc.tar.gz",
        "hello-2.1.0-aarch64-pc-windows-msvc.tar.gz",
    ] {
        use std::fmt::Write as _;
        let _ = writeln!(sha_body, "{archive_sha}  {name}");
    }
    (release_json, sha_body)
}

fn spawn_mock_github_server(
    archive_bytes: Vec<u8>,
    archive_sha: &str,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());
    let (release_json, sha_body) = mock_github_release_payload(&base, archive_sha);
    let handle = std::thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (ctype, body): (&str, Vec<u8>) = if path.ends_with("/releases/latest") {
                ("application/json", release_json.as_bytes().to_vec())
            } else if path.ends_with(".sha256") {
                ("text/plain", sha_body.as_bytes().to_vec())
            } else {
                ("application/octet-stream", archive_bytes.clone())
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (base, handle)
}

#[test]
fn cross_platform_targets_os_skip_raw_and_aqua_local_registry() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let user_bin = tempfile::tempdir().unwrap();

    let raw_bin = dir.path().join("rawcli");
    std::fs::write(&raw_bin, "#!/bin/sh\necho raw-ok\n").unwrap();

    let (os_skip_id, os_skip_provider) = if cfg!(windows) {
        ("linux-apt-only", "apt")
    } else {
        ("win-choco-only", "choco")
    };

    let (aqua_tgz, aqua_sha) = create_tool_archive(
        dir.path(),
        "acme_1.0.0_linux_amd64.tar.gz",
        "acme-cli",
        "aqua-ok",
    );
    let aqua_file_url = if cfg!(windows) {
        format!("file:///{}", aqua_tgz.to_string_lossy().replace('\\', "/"))
    } else {
        format!("file://{}", aqua_tgz.display())
    };
    std::fs::create_dir_all(dir.path().join("aqua-reg/pkgs/acme/acme-cli")).unwrap();
    std::fs::write(
        dir.path().join("aqua-reg/pkgs/acme/acme-cli/registry.yaml"),
        format!(
            "packages:\n  - type: http\n    repo_owner: acme\n    repo_name: acme-cli\n    url: \"{aqua_file_url}\"\n    format: tar.gz\n    files:\n      - name: acme-cli\n",
        ),
    )
    .unwrap();

    std::fs::write(
        dir.path().join(".vaelenv.ts"),
        format!(
            r#"
import {{ defineConfig }} from "vael:hearth";
export default defineConfig({{
  tools: [
    {{ id: {os_skip_id:?}, provider: {os_skip_provider:?} }},
    {{ id: "rawcli", provider: "archive", target: "user", version: "1.0.0", url: {:?}, format: "raw", binaries: ["rawcli"] }},
    {{ id: "aqua:acme/acme-cli", version: "v1.0.0", registryPath: "./aqua-reg", sha256: {:?} }},
  ],
}});
"#,
            raw_bin.display().to_string(),
            aqua_sha
        ),
    )
    .unwrap();

    let install_out = Command::new(vh_bin())
        .current_dir(dir.path())
        .env("VAELHEARTH_DATA_HOME", data.path())
        .env("VAELHEARTH_USER_BIN", user_bin.path())
        .args(["--format", "json", "tool", "install"])
        .output()
        .unwrap();
    assert!(
        install_out.status.success(),
        "install failed: {install_out:?}"
    );
    let outcomes: Vec<serde_json::Value> = serde_json::from_slice(&install_out.stdout).unwrap();
    assert_eq!(outcomes[0]["status"], "skipped");
    assert_eq!(outcomes[0]["provider"], os_skip_provider);
    assert_eq!(outcomes[1]["status"], "installed");
    assert_eq!(outcomes[1]["target"], "user");
    assert!(user_bin.path().join("rawcli").exists());
    assert_eq!(outcomes[2]["status"], "installed");
    assert_eq!(outcomes[2]["provider"], "aqua");

    // Incompatible explicit target (e.g. brew + project on Linux/macOS) fails with VH345.
    let bad_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        bad_dir.path().join("vaelenv.yaml"),
        "format_version: 1\ntools:\n  - id: foo\n    provider: brew\n    target: project\n",
    )
    .unwrap();
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        let bad = Command::new(vh_bin())
            .current_dir(bad_dir.path())
            .env("VAELHEARTH_DATA_HOME", data.path())
            .args(["tool", "install"])
            .output()
            .unwrap();
        let bad_err = String::from_utf8_lossy(&bad.stderr);
        assert!(!bad.status.success());
        assert!(
            bad_err.contains("VH345"),
            "expected VH345 in stderr, got: {bad_err}"
        );
    }
}

#[test]
fn github_mock_mise_asset_selection_tofu_and_locked_install() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (tgz, sha) = create_tool_archive(dir.path(), "payload.tar.gz", "hello", "gh-hello-v2.1.0");
    let bytes = std::fs::read(&tgz).unwrap();
    let (api_base, _srv) = spawn_mock_github_server(bytes, &sha);

    std::fs::write(
        dir.path().join(".vaelenv.ts"),
        format!(
            r#"
import {{ defineConfig }} from "vael:hearth";
export default defineConfig({{
  tools: [
    {{
      id: "github:acme/hello",
      apiBase: "{api_base}",
      libc: "musl",
      exclude: ["*gnu*"],
      binaries: ["hello"],
    }},
  ],
}});
"#
        ),
    )
    .unwrap();

    let lock = run_vh(dir.path(), data.path(), &["tool", "lock"]);
    assert!(lock.status.success(), "github lock failed: {lock:?}");
    let lock_body = std::fs::read_to_string(dir.path().join("vaelenv.lock")).unwrap();
    assert!(lock_body.contains(&sha));
    assert!(lock_body.contains("v2.1.0"));

    let install = run_vh(dir.path(), data.path(), &["tool", "install", "--locked"]);
    assert!(
        install.status.success(),
        "locked github install failed: {install:?}"
    );
    let exec_out = run_vh(dir.path(), data.path(), &["exec", "--", "hello"]);
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout).trim(),
        "gh-hello-v2.1.0"
    );
}

fn run_shim_output(shim: &Path, cwd: &Path, data: &Path) -> String {
    #[cfg(windows)]
    let out = Command::new("cmd")
        .args(["/C", &shim.to_string_lossy()])
        .current_dir(cwd)
        .env("VAELHEARTH_DATA_HOME", data)
        .output()
        .unwrap();
    #[cfg(not(windows))]
    let out = Command::new(shim)
        .current_dir(cwd)
        .env("VAELHEARTH_DATA_HOME", data)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn multicall_shims_and_shell_hook_switch_paths_without_pollution() {
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let proj_a = root.path().join("proj-a");
    let proj_b = root.path().join("proj-b");
    let empty_dir = root.path().join("outside");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();
    std::fs::create_dir_all(&empty_dir).unwrap();

    let (arch_a, sha_a) = create_tool_archive(&proj_a, "v1.tar.gz", "shimtool", "from-proj-a-v1");
    let (arch_b, sha_b) = create_tool_archive(&proj_b, "v2.tar.gz", "shimtool", "from-proj-b-v2");
    std::fs::write(
        proj_a.join("vaelenv.yaml"),
        format!(
            "format_version: 1\ntools:\n  - id: shimtool\n    version: \"1.0.0\"\n    url: {}\n    sha256: \"{sha_a}\"\n    binaries: [shimtool]\n",
            serde_json::to_string(&arch_a.display().to_string()).unwrap(),
        ),
    )
    .unwrap();
    std::fs::write(
        proj_b.join("vaelenv.yaml"),
        format!(
            "format_version: 1\ntools:\n  - id: shimtool\n    version: \"2.0.0\"\n    url: {}\n    sha256: \"{sha_b}\"\n    binaries: [shimtool]\n",
            serde_json::to_string(&arch_b.display().to_string()).unwrap(),
        ),
    )
    .unwrap();

    assert!(
        run_vh(&proj_a, data.path(), &["tool", "install"])
            .status
            .success()
    );
    assert!(
        run_vh(&proj_b, data.path(), &["tool", "install"])
            .status
            .success()
    );
    assert!(
        run_vh(&proj_a, data.path(), &["tool", "reshim"])
            .status
            .success()
    );

    #[cfg(windows)]
    let shim = data.path().join("shims/shimtool.cmd");
    #[cfg(not(windows))]
    let shim = data.path().join("shims/shimtool");
    assert!(
        shim.exists(),
        "expected generated shim at {}",
        shim.display()
    );

    assert_eq!(
        run_shim_output(&shim, &proj_a, data.path()),
        "from-proj-a-v1"
    );
    assert_eq!(
        run_shim_output(&shim, &proj_b, data.path()),
        "from-proj-b-v2"
    );

    let hook = run_vh(&proj_a, data.path(), &["shell", "hook", "bash", "--shims"]);
    assert!(hook.status.success());
    let hook_str = String::from_utf8_lossy(&hook.stdout);
    assert!(hook_str.contains("PROMPT_COMMAND"));
    assert!(hook_str.contains("shims"));

    let act_a = run_vh(
        &proj_a,
        data.path(),
        &["shell", "activate", "bash", "--hook"],
    );
    let act_a_str = String::from_utf8_lossy(&act_a.stdout);
    assert!(act_a_str.contains("__VH_PREV_TOOL_PATHS"));
    let prev_val = act_a_str
        .lines()
        .find_map(|l| l.strip_prefix("export __VH_PREV_TOOL_PATHS="))
        .unwrap()
        .trim_matches('\'');

    let joined_path = std::env::join_paths([PathBuf::from(prev_val), empty_dir.clone()])
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let leave = Command::new(vh_bin())
        .current_dir(&empty_dir)
        .env("VAELHEARTH_DATA_HOME", data.path())
        .env("__VH_PREV_TOOL_PATHS", prev_val)
        .env("PATH", joined_path)
        .args(["shell", "activate", "bash", "--hook"])
        .output()
        .unwrap();
    assert!(leave.status.success());
    let leave_str = String::from_utf8_lossy(&leave.stdout);
    assert!(leave_str.contains("unset __VH_PREV_TOOL_PATHS"));
    assert!(!leave_str.contains("1.0.0/bin"));
}

/// (tool id, archive member, binaries spec, installed dest basename,
/// forbidden sibling basename, exec name)
#[cfg(windows)]
type DestCase = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
);

/// Windows destination controls for the implicit-bare-selector fix: explicit
/// `.exe` destinations stay exact (no double suffix), explicit `src:dest`
/// remains exact, and a genuinely extensionless member installs extensionless.
/// (The bare-name + `.exe`-member path itself is exercised by the lifecycle,
/// JS/self-use, aqua, GitHub, and multicall tests above.)
#[cfg(windows)]
#[test]
fn windows_explicit_and_noextension_destinations_preserved() {
    let fixture_dir = tempfile::tempdir().unwrap();
    let exe_bytes = compile_fixture_exe(fixture_dir.path(), "toolsvc", "ok-toolsvc");

    // (tool id, archive member, binaries spec, installed dest basename,
    //  forbidden sibling basename, exec name)
    let cases: [DestCase; 4] = [
        (
            "toolsvc",
            "toolsvc.exe",
            "toolsvc.exe",
            "toolsvc.exe",
            None,
            Some("toolsvc"),
        ),
        ("plainbin", "plainbin", "plainbin", "plainbin", None, None),
        (
            "toolsvc",
            "toolsvc.exe",
            "toolsvc.exe:renamed.exe",
            "renamed.exe",
            None,
            Some("renamed"),
        ),
        // Explicit extensionless destination stays exact: matching toolsvc.exe
        // installs `renamed`, never `renamed.exe` (and is not executed here).
        (
            "toolsvc",
            "toolsvc.exe",
            "toolsvc:renamed",
            "renamed",
            Some("renamed.exe"),
            None,
        ),
    ];
    for (id, member, spec, dest_name, absent_dest, exec_name) in cases {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (archive, sha) = write_tool_archive(dir.path(), "payload.tar.gz", member, &exe_bytes);
        let manifest = format!(
            "format_version: 1\ntools:\n  - id: {id}\n    version: \"1.0.0\"\n    url: {}\n    sha256: \"{sha}\"\n    binaries: [\"{spec}\"]\n",
            serde_json::to_string(&archive.display().to_string()).unwrap()
        );
        std::fs::write(dir.path().join("vaelenv.yaml"), manifest).unwrap();
        let install = run_vh(dir.path(), data.path(), &["tool", "install"]);
        assert!(
            install.status.success(),
            "install {spec} failed: {install:?}"
        );
        let dest = data
            .path()
            .join(format!("tools/{id}/1.0.0/bin/{dest_name}"));
        assert!(dest.is_file(), "expected installed destination {dest:?}");
        if let Some(absent) = absent_dest {
            let absent_path = dest.with_file_name(absent);
            assert!(
                !absent_path.exists(),
                "exact destination must not gain a suffix: {absent_path:?} exists"
            );
        }
        if let Some(exec_name) = exec_name {
            let exec_out = run_vh(dir.path(), data.path(), &["exec", "--", exec_name]);
            assert!(
                exec_out.status.success(),
                "exec {exec_name} failed: {exec_out:?}"
            );
            assert_eq!(
                String::from_utf8_lossy(&exec_out.stdout).trim(),
                "ok-toolsvc"
            );
        }
    }
}

/// Stale-install repair (Windows, isolated fixture): an install made before
/// the bare-selector fix has an extensionless `bin/greeter` and a receipt
/// recording `binaries: ["greeter"]`. Ordinary same-version install reuses
/// that receipt and does not repair it; the documented repair
/// (`vh tool remove greeter` then install again) yields `bin/greeter.exe`,
/// a receipt recording `greeter.exe`, and a callable tool.
#[cfg(windows)]
#[test]
fn windows_stale_extensionless_install_repair_via_remove_and_reinstall() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let fixture_dir = tempfile::tempdir().unwrap();
    let exe_bytes = compile_fixture_exe(fixture_dir.path(), "greeter", "hello-from-greeter");
    let (archive, sha) = create_tool_archive(
        dir.path(),
        "greeter.tar.gz",
        "greeter",
        "hello-from-greeter",
    );
    let url = archive.display().to_string();
    let manifest = format!(
        "format_version: 1\ntools:\n  - id: greeter\n    version: \"1.2.3\"\n    url: {}\n    sha256: \"{sha}\"\n    binaries: [greeter]\n",
        serde_json::to_string(&url).unwrap()
    );
    std::fs::write(dir.path().join("vaelenv.yaml"), manifest).unwrap();

    // Seed the stale pre-fix install: extensionless binary + matching receipt.
    let bin_dir = data.path().join("tools/greeter/1.2.3/bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("greeter"), &exe_bytes).unwrap();
    let stale_receipt = serde_json::json!({
        "id": "greeter",
        "version": "1.2.3",
        "provider": "archive",
        "target_triple": null,
        "sha256": sha,
        "source": url,
        "bin_dir": bin_dir.display().to_string(),
        "binaries": ["greeter"],
        "pinned": true,
        "target": "project",
        "projects": [],
    });
    std::fs::write(
        data.path().join("tools/greeter/1.2.3/receipt.json"),
        serde_json::to_string_pretty(&stale_receipt).unwrap(),
    )
    .unwrap();

    // Ordinary install reuses the stale receipt without repairing the name.
    let install = run_vh(dir.path(), data.path(), &["tool", "install"]);
    assert!(install.status.success(), "install failed: {install:?}");
    assert!(bin_dir.join("greeter").is_file());
    assert!(!bin_dir.join("greeter.exe").exists());

    // Documented repair: remove this tool, then install again.
    let remove = run_vh(dir.path(), data.path(), &["tool", "remove", "greeter"]);
    assert!(remove.status.success(), "remove failed: {remove:?}");
    assert!(
        !data
            .path()
            .join("tools/greeter/1.2.3/receipt.json")
            .exists(),
        "remove must clear the stale receipt"
    );
    let reinstall = run_vh(dir.path(), data.path(), &["tool", "install"]);
    assert!(
        reinstall.status.success(),
        "reinstall failed: {reinstall:?}"
    );
    assert!(bin_dir.join("greeter.exe").is_file());
    assert!(!bin_dir.join("greeter").exists());
    let receipt: serde_json::Value = serde_json::from_slice(
        &std::fs::read(data.path().join("tools/greeter/1.2.3/receipt.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(receipt["binaries"], serde_json::json!(["greeter.exe"]));

    let exec_out = run_vh(dir.path(), data.path(), &["exec", "--", "greeter"]);
    assert!(
        exec_out.status.success(),
        "exec after repair failed: {exec_out:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout).trim(),
        "hello-from-greeter"
    );
}
