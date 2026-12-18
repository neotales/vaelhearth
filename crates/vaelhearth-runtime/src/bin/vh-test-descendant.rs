// Deterministic descendant fixture for timeout-supervision tests.
//
// Roles:
// - `descendant <pid-file> <seconds>`: writes its own pid to `<pid-file>`
//   (flushed and synced), announces readiness on stdout and stderr, then sleeps
//   holding the inherited stdout/stderr handles open.
// - `parent <pid-file> <mode> <seconds>`: spawns `descendant` with explicitly
//   inherited stdout/stderr, waits for the pid-file handshake, then either waits
//   for the descendant (`wait-ready`) or exits immediately
//   (`leader-exits-first`).
//
// Deterministic on every platform: no shell, no `Start-Process`, the pid in the
// handshake file is reported by the actual descendant process. (Plain comments,
// not inner doc comments, so this file can be included by the vhearth bin.)

use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// How long `parent` waits for the descendant pid handshake before failing.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

fn usage() -> ExitCode {
    eprintln!(
        "usage: vh-test-descendant descendant <pid-file> <seconds> | \
         parent <pid-file> <wait-ready|leader-exits-first> <seconds>"
    );
    ExitCode::from(2)
}

fn write_pid_file(path: &Path) {
    let mut file = std::fs::File::create(path).expect("create pid file");
    write!(file, "{}", std::process::id()).expect("write pid file");
    file.sync_all().expect("sync pid file");
}

fn wait_pid_handshake(path: &Path) {
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.trim().parse::<u32>().is_ok()
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "descendant pid handshake timed out: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_descendant(pid_file: &Path, seconds: u64) -> ExitCode {
    write_pid_file(pid_file);
    let pid = std::process::id();
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "descendant-ready {pid}");
    let _ = stdout.flush();
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "descendant-ready-stderr {pid}");
    let _ = stderr.flush();
    std::thread::sleep(Duration::from_secs(seconds));
    ExitCode::SUCCESS
}

fn run_parent(pid_file: &Path, mode: &str, seconds: u64) -> ExitCode {
    let exe = std::env::current_exe().expect("current exe");
    let mut descendant = Command::new(exe)
        .arg("descendant")
        .arg(pid_file.as_os_str())
        .arg(seconds.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn descendant");
    wait_pid_handshake(pid_file);
    match mode {
        "wait-ready" => match descendant.wait() {
            Ok(status) => {
                ExitCode::from(u8::try_from(status.code().unwrap_or(1).clamp(0, 255)).unwrap_or(1))
            }
            Err(err) => {
                eprintln!("vh-test-descendant: waiting for descendant failed: {err}");
                ExitCode::from(1)
            }
        },
        "leader-exits-first" => ExitCode::SUCCESS,
        other => {
            eprintln!("vh-test-descendant: unknown mode {other:?}");
            usage()
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("descendant") if args.len() == 3 => {
            let Ok(seconds) = args[2].parse::<u64>() else {
                return usage();
            };
            run_descendant(Path::new(&args[1]), seconds)
        }
        Some("parent") if args.len() == 4 => {
            let Ok(seconds) = args[3].parse::<u64>() else {
                return usage();
            };
            run_parent(Path::new(&args[1]), &args[2], seconds)
        }
        _ => usage(),
    }
}
