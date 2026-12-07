//! The `admit` program on the real OS: usage, a refusal, the command's exit code passed through, and the relay
//! (a yielding command stopped for a more important one, then started again by admit itself).
//! The commands are THIS test binary, run as `role` with a role in ADMIT_CLI_ROLE.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ROLE: &str = "ADMIT_CLI_ROLE";

/// `exit:<n>` exits n; `yield:<file>` holds its room the first time (until stopped), then exits 0.
#[test]
fn role() {
    match std::env::var(ROLE).as_deref() {
        Ok(r) if r.starts_with("exit:") => std::process::exit(r[5..].parse().unwrap()),
        Ok(r) if r.starts_with("yield:") => {
            let mark = &r[6..];
            if std::fs::metadata(mark).is_err() {
                std::fs::write(mark, "").unwrap();
                std::thread::sleep(std::time::Duration::from_secs(60));
                std::process::exit(9);
            }
        }
        _ => {}
    }
}

fn admit(base: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_admit"));
    c.env("ADMIT_MACHINE_CONF", base.join("machine.conf")).env("ADMIT_LEDGER", base.join("ledger"));
    c
}

fn me() -> PathBuf {
    std::env::current_exe().unwrap()
}

fn role_args<'a>(me: &'a Path) -> [&'a str; 5] {
    [me.to_str().unwrap(), "--exact", "role", "--quiet", "--nocapture"]
}

#[test]
fn the_program_is_the_same_door() {
    let base = std::env::temp_dir().join(format!("admit-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("machine.conf"), "floor-mb 0\n").unwrap();
    let me = me();

    // Usage.
    assert_eq!(admit(&base).arg("run").output().unwrap().status.code(), Some(2));
    // A refusal by addition, named, exit 4.
    let o = admit(&base).args(["run", "--no-wait", "--max", "999999999", "--"]).args(role_args(&me)).output().unwrap();
    assert_eq!(o.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&o.stderr).contains("REFUSED by the memory door"));
    // The command's own exit code passes through.
    let o = admit(&base).args(["run", "--max", "256", "--"]).args(role_args(&me)).env(ROLE, "exit:7").output().unwrap();
    assert_eq!(o.status.code(), Some(7));

    // The relay: a yielding command (priority 1) gives way to a more important one and starts again by itself.
    let mark = base.join("yield");
    let build = admit(&base)
        .args(["run", "--name", "bench vm", "--priority", "1", "--yields", "--max", "1500", "--"])
        .args(role_args(&me))
        .env(ROLE, format!("yield:{}", mark.display()))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..500 {
        if mark.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(mark.exists(), "the yielding command never started");
    // `jobs`: the running job in its stable form, filtered by priority; a bad filter is a usage error.
    let jobs = |a: &[&str]| String::from_utf8(admit(&base).arg("jobs").args(a).output().unwrap().stdout).unwrap();
    let all = jobs(&[]);
    let f: Vec<&str> = all.trim_end().split('\t').collect();
    assert_eq!((f.len(), f[1], f[2], f[4]), (5, "1", "y", "bench vm"), "{all}");
    assert!(f[0].parse::<u32>().is_ok() && f[3].parse::<u64>().is_ok(), "{all}");
    assert_eq!(jobs(&["--below", "2"]), all);
    assert_eq!(jobs(&["--below", "1"]), "");
    assert_eq!(admit(&base).args(["jobs", "--below", "x"]).output().unwrap().status.code(), Some(2));
    let left = admit::memory_left_mb().unwrap();
    let want = (left - 1_000).to_string();
    let o = admit(&base).args(["run", "--name", "ai answer", "--priority", "2", "--max", &want, "--"]).args(role_args(&me)).env(ROLE, "exit:0").output().unwrap();
    assert_eq!(o.status.code(), Some(0), "the important command: {}", String::from_utf8_lossy(&o.stderr));
    let o = build.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{said}");
    assert!(said.contains("GAVE WAY: ai answer matters more"), "{said}");
    let _ = std::fs::remove_dir_all(&base);
}
