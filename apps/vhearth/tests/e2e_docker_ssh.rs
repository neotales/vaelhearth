use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const E2E_IMAGE: &str = "vaelhearth-e2e-sshd:local";
const PAYLOAD: &str = "vaelhearth-docker-ssh-e2e-payload\n";

const MANIFEST_TEMPLATE: &str = r#"format_version: 1
env:
  VH_SSH_PORT: "__PORT__"
  VH_CONTAINER: "__CONTAINER__"
inventory:
  hosts:
    sandbox:
      host: 127.0.0.1
      port: __PORT__
      username: tester
      private_key: keys/client_ed25519
      known_hosts: keys/known_hosts
tasks:
  keygen:
    use: bash
    cwd: keys
    run: |
      set -euo pipefail
      rm -f ssh_host_ed25519_key ssh_host_ed25519_key.pub client_ed25519 client_ed25519.pub authorized_keys known_hosts sshd_config
      ssh-keygen -t ed25519 -N "" -f ssh_host_ed25519_key -q
      ssh-keygen -t ed25519 -N "" -f client_ed25519 -q
      cp client_ed25519.pub authorized_keys
      awk -v p="$VH_SSH_PORT" '{print "[127.0.0.1]:" p " " $1 " " $2}' ssh_host_ed25519_key.pub > known_hosts
      printf '%s\n' \
        'Port 22' \
        'ListenAddress 0.0.0.0' \
        'HostKey /etc/ssh-e2e/ssh_host_ed25519_key' \
        'AuthorizedKeysFile /etc/ssh-e2e/authorized_keys' \
        'StrictModes no' \
        'PasswordAuthentication no' \
        'PubkeyAuthentication yes' \
        'Subsystem sftp internal-sftp' \
        'AllowUsers tester' > sshd_config
      chmod 755 .
      chmod 600 ssh_host_ed25519_key client_ed25519
      chmod 644 authorized_keys known_hosts sshd_config ssh_host_ed25519_key.pub client_ed25519.pub
  docker_up:
    use: bash
    run: |
      set -euo pipefail
      docker rm -f "$VH_CONTAINER" >/dev/null 2>&1 || true
      docker run -d --rm --name "$VH_CONTAINER" \
        -p "127.0.0.1:${VH_SSH_PORT}:22" \
        -v "${PWD}/keys:/etc/ssh-e2e:ro" \
        __IMAGE__ >/dev/null
      python3 -c '
      import os, socket, sys, time
      port = int(os.environ["VH_SSH_PORT"])
      for _ in range(40):
          try:
              with socket.create_connection(("127.0.0.1", port), timeout=1.0) as s:
                  s.settimeout(1.0)
                  banner = s.recv(64)
                  if banner.startswith(b"SSH-"):
                      sys.exit(0)
          except OSError:
              time.sleep(0.2)
      sys.exit("sshd banner timed out")
      '
  ssh_work:
    use: vaeljs
    run: |
      import { client } from "vael:inventory";
      import { readTextFile, writeTextFile } from "vael:fs";

      const conn = client("sandbox");
      writeTextFile("upload.txt", "__PAYLOAD__");
      const cmdRes = conn.execSync("uname -s && id -un");
      if (cmdRes.status !== 0) {
        throw new Error(`remote exec failed: ${cmdRes.stderrText()}`);
      }
      conn.sftp.mkdirSync("/tmp/vh-remote/work");
      conn.sftp.uploadSync("upload.txt", "/tmp/vh-remote/work/payload.txt");
      const stat = conn.sftp.statSync("/tmp/vh-remote/work/payload.txt");
      const listing = conn.sftp.readDirSync("/tmp/vh-remote/work").map((e) => e.name);
      conn.sftp.downloadSync("/tmp/vh-remote/work/payload.txt", "downloaded.txt");
      conn.sftp.removeSync("/tmp/vh-remote/work/payload.txt");
      const closed = conn.closeSync();
      const downloaded = readTextFile("downloaded.txt");
      writeTextFile("ssh-proof.json", JSON.stringify({
        exec_out: cmdRes.stdoutText().trim().split(/\s+/),
        stat_size: stat.size,
        stat_is_file: stat.isFile,
        listing,
        downloaded,
        closed,
      }));
  docker_down:
    use: bash
    if: "always"
    run: |
      docker rm -f "$VH_CONTAINER" >/dev/null 2>&1 || true
      if [ -n "$(docker ps -a -q --filter "name=^${VH_CONTAINER}$")" ]; then
        echo "container still present: $VH_CONTAINER" >&2
        exit 1
      fi
jobs:
  ssh_e2e:
    steps:
      - task: keygen
      - task: docker_up
      - task: ssh_work
      - name: cleanup_docker
        task: docker_down
        if: "always"
"#;

fn vh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_vh")
}

struct ContainerGuard {
    name: String,
}

impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.name])
            .output();
    }
}

fn free_tcp_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[cfg(unix)]
fn docker_available() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.OSType}}"])
        .output()
        .is_ok_and(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .eq_ignore_ascii_case("linux")
        })
}

#[cfg(not(unix))]
fn docker_available() -> bool {
    false
}

fn container_exists(name: &str) -> bool {
    let out = Command::new("docker")
        .args(["ps", "-a", "-q", "--filter", &format!("name=^{name}$")])
        .output()
        .unwrap();
    !String::from_utf8_lossy(&out.stdout).trim().is_empty()
}

fn ensure_sshd_image() {
    let inspect = Command::new("docker")
        .args(["image", "inspect", E2E_IMAGE])
        .output()
        .unwrap();
    if inspect.status.success() {
        return;
    }

    let build_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        build_dir.path().join("Dockerfile"),
        r#"FROM alpine:3.21
RUN apk add --no-cache openssh-server openssh-sftp-server \
    && adduser -D -s /bin/sh tester \
    && passwd -u tester \
    && mkdir -p /run/sshd /tmp/vh-remote /etc/ssh-e2e \
    && chmod 0777 /tmp/vh-remote
EXPOSE 22
CMD ["/usr/sbin/sshd", "-D", "-e", "-f", "/etc/ssh-e2e/sshd_config"]
"#,
    )
    .unwrap();

    let built = Command::new("docker")
        .args(["build", "-t", E2E_IMAGE, "."])
        .current_dir(build_dir.path())
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "docker build {E2E_IMAGE} failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr),
    );
}

fn run_vh(dir: &Path, state: &Path, cache: &Path, args: &[&str]) -> Output {
    Command::new(vh_bin())
        .current_dir(dir)
        .env("VAELHEARTH_STATE_HOME", state)
        .env("VAELHEARTH_CACHE_HOME", cache)
        .args(args)
        .output()
        .unwrap()
}

fn write_docker_ssh_manifest(dir: &Path, port: u16, container_name: &str) {
    let payload_escaped = PAYLOAD.replace('\n', "\\n");
    let yaml = MANIFEST_TEMPLATE
        .replace("__PORT__", &port.to_string())
        .replace("__CONTAINER__", container_name)
        .replace("__IMAGE__", E2E_IMAGE)
        .replace("__PAYLOAD__", &payload_escaped);
    std::fs::write(dir.join("vaelenv.yaml"), yaml).unwrap();
}

const TS_MANIFEST_TEMPLATE: &str = r#"import { defineConfig } from "vael:hearth";
import { task, job } from "vael:tasks";
import { client } from "vael:inventory";
import { readTextFile, writeTextFile } from "vael:fs";

defineConfig({
  env: {
    VH_SSH_PORT: "__PORT__",
    VH_CONTAINER: "__CONTAINER__",
  },
  inventory: {
    hosts: {
      sandbox: {
        host: "127.0.0.1",
        port: __PORT__,
        username: "tester",
        privateKey: "keys/client_ed25519",
        knownHosts: "keys/known_hosts",
      },
    },
  },
});

task("keygen", {
  use: "bash",
  cwd: "keys",
  run: `set -euo pipefail
rm -f ssh_host_ed25519_key ssh_host_ed25519_key.pub client_ed25519 client_ed25519.pub authorized_keys known_hosts sshd_config
ssh-keygen -t ed25519 -N "" -f ssh_host_ed25519_key -q
ssh-keygen -t ed25519 -N "" -f client_ed25519 -q
cp client_ed25519.pub authorized_keys
awk -v p="$VH_SSH_PORT" '{print "[127.0.0.1]:" p " " $1 " " $2}' ssh_host_ed25519_key.pub > known_hosts
printf '%s\\n' 'Port 22' 'ListenAddress 0.0.0.0' 'HostKey /etc/ssh-e2e/ssh_host_ed25519_key' 'AuthorizedKeysFile /etc/ssh-e2e/authorized_keys' 'StrictModes no' 'PasswordAuthentication no' 'PubkeyAuthentication yes' 'Subsystem sftp internal-sftp' 'AllowUsers tester' > sshd_config
chmod 755 .
chmod 600 ssh_host_ed25519_key client_ed25519
chmod 644 authorized_keys known_hosts sshd_config ssh_host_ed25519_key.pub client_ed25519.pub`,
});

task("docker_up", {
  use: "bash",
  run: `set -euo pipefail
docker rm -f "$VH_CONTAINER" >/dev/null 2>&1 || true
docker run -d --rm --name "$VH_CONTAINER" -p "127.0.0.1:\${VH_SSH_PORT}:22" -v "\${PWD}/keys:/etc/ssh-e2e:ro" __IMAGE__ >/dev/null
python3 -c '
import os, socket, sys, time
port = int(os.environ["VH_SSH_PORT"])
for _ in range(40):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=1.0) as s:
            s.settimeout(1.0)
            banner = s.recv(64)
            if banner.startswith(b"SSH-"):
                sys.exit(0)
    except OSError:
        time.sleep(0.2)
sys.exit("sshd banner timed out")
'`,
});

task("ssh_work", {
  run() {
    const conn = client("sandbox");
    writeTextFile("upload.txt", "__PAYLOAD__");
    const cmdRes = conn.execSync("uname -s && id -un");
    if (cmdRes.status !== 0) {
      throw new Error(`remote exec failed: ${cmdRes.stderrText()}`);
    }
    conn.sftp.mkdirSync("/tmp/vh-remote/work");
    conn.sftp.uploadSync("upload.txt", "/tmp/vh-remote/work/payload.txt");
    const stat = conn.sftp.statSync("/tmp/vh-remote/work/payload.txt");
    const listing = conn.sftp.readDirSync("/tmp/vh-remote/work").map((e) => e.name);
    conn.sftp.downloadSync("/tmp/vh-remote/work/payload.txt", "downloaded.txt");
    conn.sftp.removeSync("/tmp/vh-remote/work/payload.txt");
    const closed = conn.closeSync();
    const downloaded = readTextFile("downloaded.txt");
    writeTextFile("ssh-proof.json", JSON.stringify({
      exec_out: cmdRes.stdoutText().trim().split(/\s+/),
      stat_size: stat.size,
      stat_is_file: stat.isFile,
      listing,
      downloaded,
      closed,
    }));
  },
});

task("docker_down", {
  use: "bash",
  if: "always",
  run: `docker rm -f "$VH_CONTAINER" >/dev/null 2>&1 || true
if [ -n "$(docker ps -a -q --filter "name=^\${VH_CONTAINER}$")" ]; then
  echo "container still present: $VH_CONTAINER" >&2
  exit 1
fi`,
});

job("ssh_e2e", {
  steps: [
    { task: "keygen" },
    { task: "docker_up" },
    { task: "ssh_work" },
    {
      id: "verify_ts_step",
      run() {
        writeTextFile("ts-step-ran.txt", "ok");
      },
    },
    { name: "cleanup_docker", task: "docker_down", if: "always" },
  ],
});
"#;

fn write_docker_ssh_ts_manifest(dir: &Path, port: u16, container_name: &str) {
    let payload_escaped = PAYLOAD.replace('\n', "\\n");
    let ts = TS_MANIFEST_TEMPLATE
        .replace("__PORT__", &port.to_string())
        .replace("__CONTAINER__", container_name)
        .replace("__IMAGE__", E2E_IMAGE)
        .replace("__PAYLOAD__", &payload_escaped);
    std::fs::write(dir.join("vaelenv.ts"), ts).unwrap();
}

fn require_docker_or_skip() -> bool {
    let require_docker = std::env::var("VAELHEARTH_REQUIRE_DOCKER_E2E").as_deref() == Ok("1");
    if docker_available() {
        return true;
    }
    assert!(
        !require_docker,
        "VAELHEARTH_REQUIRE_DOCKER_E2E=1 but `docker info` failed"
    );
    eprintln!(
        "skipping docker ssh e2e because docker daemon is unavailable and VAELHEARTH_REQUIRE_DOCKER_E2E != 1"
    );
    false
}

fn run_and_assert_docker_ssh_e2e(dir: &Path, state: &Path, cache: &Path, container_name: &str) {
    let denied = run_vh(
        dir,
        state,
        cache,
        &["--strict-trust", "job", "run", "ssh_e2e"],
    );
    assert!(!denied.status.success(), "expected strict trust denial");
    let denied_err = String::from_utf8_lossy(&denied.stderr);
    assert!(
        denied_err.contains("VH502"),
        "expected VH502 denial, got:\n{denied_err}"
    );
    assert!(
        !container_exists(container_name),
        "docker_down did not clean up container after strict failure"
    );

    assert!(
        run_vh(dir, state, cache, &["trust", "add"])
            .status
            .success()
    );
    assert!(
        run_vh(dir, state, cache, &["trust", "add", "--host", "sandbox"])
            .status
            .success()
    );

    let run_ok = run_vh(
        dir,
        state,
        cache,
        &["--strict-trust", "job", "run", "ssh_e2e"],
    );
    assert!(
        run_ok.status.success(),
        "ssh_e2e failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run_ok.stdout),
        String::from_utf8_lossy(&run_ok.stderr),
    );

    let proof_raw = std::fs::read_to_string(dir.join("ssh-proof.json")).unwrap();
    let proof: serde_json::Value = serde_json::from_str(&proof_raw).unwrap();
    assert_eq!(proof["exec_out"], serde_json::json!(["Linux", "tester"]));
    assert_eq!(proof["stat_size"], PAYLOAD.len());
    assert_eq!(proof["stat_is_file"], true);
    assert_eq!(proof["listing"], serde_json::json!(["payload.txt"]));
    assert_eq!(proof["downloaded"], PAYLOAD);
    assert_eq!(proof["closed"], true);
    assert!(
        !container_exists(container_name),
        "container leaked after ssh_e2e"
    );
}

#[test]
fn e2e_docker_sshd_inventory_sftp_and_strict_trust() {
    if !require_docker_or_skip() {
        return;
    }
    ensure_sshd_image();

    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("keys")).unwrap();

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let container_name = format!("vh-e2e-yaml-{}-{nanos}", std::process::id());
    let _guard = ContainerGuard {
        name: container_name.clone(),
    };
    let port = free_tcp_port();
    write_docker_ssh_manifest(dir.path(), port, &container_name);

    run_and_assert_docker_ssh_e2e(dir.path(), state.path(), cache.path(), &container_name);
}

#[test]
fn e2e_vaelenv_ts_docker_sshd_inventory_sftp_and_strict_trust() {
    if !require_docker_or_skip() {
        return;
    }
    ensure_sshd_image();

    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("keys")).unwrap();

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let container_name = format!("vh-e2e-ts-{}-{nanos}", std::process::id());
    let _guard = ContainerGuard {
        name: container_name.clone(),
    };
    let port = free_tcp_port();
    write_docker_ssh_ts_manifest(dir.path(), port, &container_name);

    run_and_assert_docker_ssh_e2e(dir.path(), state.path(), cache.path(), &container_name);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ts-step-ran.txt")).unwrap(),
        "ok"
    );
}
