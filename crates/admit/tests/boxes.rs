//! The boxes on the real OS (DESIGN.md sections 3, 4 and 8): a capped box holds a whole tree of processes, the
//! shell stays outside it, a program born in the watched tree is boxed by the kernel's report. The processes are
//! THIS test binary run as `role` with a role in ADMIT_BOX_ROLE. 🛑 Never `adopt_session` here: it would box the
//! session running the tests.

use std::process::Command;

const ROLE: &str = "ADMIT_BOX_ROLE";

fn me() -> std::path::PathBuf {
    std::env::current_exe().unwrap()
}

fn role_cmd(role: &str) -> Command {
    let mut c = Command::new(me());
    c.args(["--exact", "role", "--quiet", "--nocapture"]).env(ROLE, role);
    c
}

/// `eat:<MB>` commits and touches that much, exits 0 (or dies when the cap refuses it);
/// `shell:<wait ms>:<MB>` waits, starts an eater of MB, exits 0 if the eater FAILED (it was boxed) and 3 if it
/// passed: the shell itself survives the full box.
#[test]
fn role() {
    match std::env::var(ROLE).as_deref() {
        Ok(r) if r.starts_with("eat:") => {
            let v = vec![1u8; r[4..].parse::<usize>().unwrap() << 20];
            std::process::exit(i32::from(v[v.len() / 2] != 1));
        }
        // Writes MB into a RAM file system (tmpfs), keeps it, exits 0: charged to the writer's cgroup.
        Ok(r) if r.starts_with("shm:") => {
            let mb: usize = r[4..].parse().unwrap();
            let path = format!("/dev/shm/admit-box-test-{}", std::process::id());
            let ok = std::fs::write(&path, vec![1u8; mb << 20]).is_ok();
            let _ = std::fs::remove_file(&path);
            std::process::exit(i32::from(!ok));
        }
        // Starts N eaters of MB at once (a fork bomb in small): exits 0 only if ALL of them passed.
        Ok(r) if r.starts_with("many:") => {
            let mut p = r[5..].split(':');
            let n: usize = p.next().unwrap().parse().unwrap();
            let mb = p.next().unwrap().to_string();
            let kids: Vec<_> = (0..n).map(|_| role_cmd(&format!("hold:{mb}")).spawn().unwrap()).collect();
            let all = kids.into_iter().all(|mut k| k.wait().is_ok_and(|s| s.success()));
            std::process::exit(i32::from(!all));
        }
        // Eats MB and holds it a moment, so siblings overlap.
        Ok(r) if r.starts_with("hold:") => {
            let v = vec![1u8; r[5..].parse::<usize>().unwrap() << 20];
            std::thread::sleep(std::time::Duration::from_millis(500));
            std::process::exit(i32::from(v[v.len() / 2] != 1));
        }
        Ok(r) if r.starts_with("shell:") => {
            let mut p = r[6..].split(':');
            let wait: u64 = p.next().unwrap().parse().unwrap();
            let mb = p.next().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(wait));
            let st = role_cmd(&format!("eat:{mb}")).status().unwrap();
            // The shell allocates AFTER its box-mate failed: it still can (it is outside the box).
            let mine = vec![1u8; 64 << 20];
            std::process::exit(if st.success() { 3 } else if mine[1] == 1 { 0 } else { 4 });
        }
        _ => {}
    }
}

/// Attack of DESIGN.md section 3 (a full applications box froze the shell living in it) and section 4 (a program
/// born in the shell's tree is boxed when the kernel reports it).
#[cfg(windows)]
#[test]
fn a_full_box_stops_its_program_never_the_shell() {
    let name = format!("Local\\admit-box-test-{}", std::process::id());
    let bx = std::sync::Arc::new(admit::AppsBox::open(&name, 96).unwrap());
    // The shell waits long enough for the kernel's report to box its child before it eats.
    let mut shell = role_cmd("shell:400:300").spawn().unwrap();
    bx.watch(shell.id()).unwrap();
    let born = std::sync::Arc::clone(&bx);
    let t = std::thread::spawn(move || {
        let mut n = 0;
        while let Some(pid) = born.next_born(5_000) {
            if born.adopt(pid).is_ok() {
                n += 1;
            }
        }
        n
    });
    let st = shell.wait().unwrap();
    assert_eq!(st.code(), Some(0), "0 = the eater was stopped by the box and the shell lived on; 3 = the eater was never boxed");
    assert!(t.join().unwrap() >= 1, "the kernel reported the eater's birth");
    assert!(bx.peak_mb().unwrap() >= 96, "the box reached its cap: {:?}", bx.peak_mb());
    // The cap moves live.
    bx.set_cap(512).unwrap();
}

/// The same attack on Linux, through systemd (DESIGN.md section 3): a slice capped by MemoryMax holds every
/// process started in it, together (a fork bomb is one total). Root only (CI job with ADMIT_REQUIRE_CEILING).
#[cfg(target_os = "linux")]
#[test]
fn a_capped_slice_holds_its_processes_together() {
    if std::env::var_os("ADMIT_REQUIRE_CEILING").is_none() {
        eprintln!("not measured: needs root and systemd (ADMIT_REQUIRE_CEILING=1)");
        return;
    }
    let slice = format!("admit-box-test-{}.slice", std::process::id());
    admit::set_slice(&slice, &["MemoryMax=96M".to_string(), "MemorySwapMax=0".to_string()]).unwrap();
    let run = |mb: u32| {
        Command::new("systemd-run")
            .args(["--quiet", "--wait", "--collect", "--slice", &slice, "--setenv", &format!("{ROLE}=eat:{mb}")])
            .arg(me())
            .args(["--exact", "role", "--quiet"])
            .status()
            .unwrap()
    };
    assert!(run(32).success(), "a small program fits");
    assert!(!run(300).success(), "a big one is stopped by the slice, not the machine");
    let _ = Command::new("systemctl").args(["stop", &slice]).status();
}

/// Attacks of DESIGN.md section 8 held by the kernel: a RAM file system fills the WRITER's box (never escapes
/// it), and many small programs together are ONE total (a fork bomb). Root only, like the test above.
#[cfg(target_os = "linux")]
#[test]
fn a_capped_slice_holds_its_processes_together_tmpfs_and_fork_bomb() {
    if std::env::var_os("ADMIT_REQUIRE_CEILING").is_none() {
        eprintln!("not measured: needs root and systemd (ADMIT_REQUIRE_CEILING=1)");
        return;
    }
    let slice = format!("admit-box-attack-{}.slice", std::process::id());
    admit::set_slice(&slice, &["MemoryMax=96M".to_string(), "MemorySwapMax=0".to_string()]).unwrap();
    let run = |role: &str| {
        Command::new("systemd-run")
            .args(["--quiet", "--wait", "--collect", "--slice", &slice, "--setenv", &format!("{ROLE}={role}")])
            .arg(me())
            .args(["--exact", "role", "--quiet"])
            .status()
            .unwrap()
            .success()
    };
    assert!(run("shm:16"), "a small RAM file fits");
    assert!(!run("shm:300"), "a RAM file bigger than the box is stopped in the box");
    assert!(run("many:2:16"), "a few small programs fit together");
    assert!(!run("many:8:40"), "eight programs of 40 MB are one total of 320 MB: stopped by the box");
    let _ = Command::new("systemctl").args(["stop", &slice]).status();
}

/// What the planner needs is readable on this OS (macOS: no box, said by `None`).
#[test]
fn the_machine_is_measured_not_described() {
    let m = admit::machine_memory();
    if cfg!(target_os = "macos") {
        assert!(m.is_none());
        return;
    }
    let (ram, _, left) = m.expect("RAM readable");
    assert!(ram > 0 && left <= ram, "{ram} {left}");
    assert!(admit::system_now_mb().is_some(), "the system's part");
}
