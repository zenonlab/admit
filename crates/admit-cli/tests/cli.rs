//! The `admit` program on the real OS: usage, a refusal, the command's exit code passed through, and the relay
//! (a yielding command stopped for a more important one, then started again by admit itself).
//! The commands are THIS test binary, run as `role` with a role in ADMIT_CLI_ROLE.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ROLE: &str = "ADMIT_CLI_ROLE";

/// `exit:<n>` exits n; `abort` dies of a signal (Unix); `yield:<file>` holds its room the first time (until stopped), then exits 0;
/// `eat:<MB>` commits and touches that much memory, then exits 0 (dies if the ceiling refuses it).
#[test]
fn role() {
    match std::env::var(ROLE).as_deref() {
        Ok(r) if r.starts_with("exit:") => std::process::exit(r[5..].parse().unwrap()),
        Ok("abort") => std::process::abort(),
        // `cores:<n>`: exits 0 only when admit told it n cores.
        Ok(r) if r.starts_with("cores:") => {
            let told = |v: &str| std::env::var(v).ok().as_deref() == Some(&r[6..]);
            std::process::exit(i32::from(!(told("ADMIT_CORES") && told("MY_JOBS"))));
        }
        Ok(r) if r.starts_with("eat:") => {
            let v = vec![1u8; r[4..].parse::<usize>().unwrap() << 20];
            std::process::exit(i32::from(v[v.len() / 2] != 1));
        }
        Ok(r) if r.starts_with("yield:") || r.starts_with("deaf:") => {
            let (kind, mark) = r.split_once(':').unwrap();
            #[cfg(unix)]
            if kind == "deaf" {
                unsafe extern "C" {
                    fn signal(number: i32, handler: usize) -> usize;
                }
                const SIGTERM: i32 = 15;
                const IGNORED: usize = 1;
                // SAFETY: plain libc call, before any thread of ours.
                unsafe { signal(SIGTERM, IGNORED) };
            }
            let _ = kind;
            if std::fs::metadata(mark).is_err() {
                std::fs::write(mark, "").unwrap();
                std::thread::sleep(std::time::Duration::from_secs(60));
                std::process::exit(9);
            }
        }
        _ => {}
    }
}

/// A machine of its own for one test: its file, its ledger.
fn machine(name: &str, conf: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("machine.conf"), conf).unwrap();
    base
}

fn admit(base: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_admit"));
    c.env("ADMIT_MACHINE_CONF", base.join("machine.conf")).env("ADMIT_LEDGER", base.join("ledger")).env_remove("ADMIT_CORES");
    c
}

/// `--learn`: no size written. A job eating 600 MB, first sized 4 x 64 = 256 (exploring for speed), fails AT it, starts again with
/// half more each time until it fits, and the peak is kept for the next run. Windows: the kernel's peak and
/// ceiling hit are known after the exit (Linux only while the scope lives; macOS has no ceiling).
#[cfg(windows)]
#[test]
fn a_learned_job_measures_itself_and_grows_at_its_ceiling() {
    let base = machine("admit-learn", "floor-mb 0\nlearn-first-mb 64\n");
    let me = me();
    let learn = |args: &[&str], role: &str| {
        let o = admit(&base).env("ADMIT_LEARNED", base.join("learned")).arg("run").args(args).arg("--").args(role_args(&me)).env(ROLE, role).output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    // Usage: a learned job is named (its key), never sized by hand AND learned again with a fixed size.
    assert_eq!(learn(&["--learn"], "exit:0").0, Some(2), "--learn without --name");
    assert_eq!(learn(&["--max", "64", "--again-at-ceiling"], "exit:0").0, Some(2), "again without --learn");
    let (code, said) = learn(&["--name", "eater", "--learn", "--again-at-ceiling"], "eat:600");
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("first run") && said.contains("started again with"), "{said}");
    let kept: u64 = std::fs::read_to_string(base.join("learned").join("eater")).unwrap().trim().parse().unwrap();
    assert!(kept >= 600, "the measured peak is kept: {kept}");
    // The next run asks from what was measured, and fits at once.
    let (code, said) = learn(&["--name", "eater", "--learn", "--again-at-ceiling"], "eat:600");
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains(&format!("learned peak {kept} MB")) && !said.contains("started again"), "{said}");
    // Without --again-at-ceiling a failure at the ceiling is said, and the next run asks more.
    let (code, said) = learn(&["--name", "small", "--learn"], "eat:600");
    assert_ne!(code, Some(0));
    assert!(said.contains("the next run asks 384 MB"), "{said}");
    let _ = std::fs::remove_dir_all(&base);
}

/// `admit sentinel --plan`: what it would hold, decided from measurements alone, nothing changed; a policy typo
/// in the machine file is a named refusal; macOS has no box and says so.
#[test]
fn the_sentinel_plans_from_measurements_and_refuses_a_typo() {
    let base = machine("admit-plan", "floor-mb 512\nprofile small\nreserve-system 1024\n");
    assert_eq!(admit(&base).args(["sentinel", "x"]).output().unwrap().status.code(), Some(2));
    let o = admit(&base).args(["sentinel", "--plan"]).output().unwrap();
    let said = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    if cfg!(target_os = "macos") {
        assert_eq!(o.status.code(), Some(4), "{said}");
    } else {
        assert_eq!(o.status.code(), Some(0), "{said}");
        assert!(said.contains("profile small") && said.contains("system reserve 1024 MB") && said.contains("applications box"), "{said}");
    }
    std::fs::write(base.join("machine.conf"), "profile huge\n").unwrap();
    let o = admit(&base).args(["sentinel", "--plan"]).output().unwrap();
    assert_eq!(o.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&o.stderr).contains("profile « huge »"));
    let _ = std::fs::remove_dir_all(&base);
}

/// Profile `small`: one heavy job at a time. A second job refused with --no-wait while the first runs, named.
#[test]
fn a_small_machine_runs_one_heavy_job_at_a_time() {
    let base = machine("admit-small", "floor-mb 0\nprofile small\n");
    let me = me();
    let mark = base.join("first");
    let first = admit(&base).args(["run", "--name", "first", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, format!("yield:{}", mark.display())).spawn().unwrap();
    for _ in 0..500 {
        if mark.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let o = admit(&base).args(["run", "--no-wait", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, "exit:0").output().unwrap();
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(4), "{said}");
    assert!(said.contains("one heavy job at a time"), "{said}");
    let mut first = first;
    let _ = first.kill();
    let _ = first.wait();
    let _ = std::fs::remove_dir_all(&base);
}

/// 2026-12-13: memory held OUTSIDE the door (nothing of the door's own to wait for) refused a waiting request at
/// once: the bench VM lost its turn while the memory came back seconds later. Now it waits (its claim is in the
/// ledger, still there after a re-decision), and only a job bigger than the whole machine is refused at once.
#[test]
fn memory_held_outside_the_door_is_waited_for_and_only_the_impossible_refused() {
    let Some((ram, swap, _)) = admit::machine_memory() else { return };
    let total = ram + swap;
    let base = std::env::temp_dir().join(format!("admit-outside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let me = me();
    // Bigger than the machine: refused at once, named.
    std::fs::write(base.join("machine.conf"), format!("floor-mb {total}\n")).unwrap();
    let o = admit(&base).args(["run", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, "exit:0").output().unwrap();
    assert_eq!(o.status.code(), Some(4), "{}", String::from_utf8_lossy(&o.stderr));
    // Exactly the machine (the floor takes what is in use now): waited for, never refused.
    std::fs::write(base.join("machine.conf"), format!("floor-mb {}\n", total - 64)).unwrap();
    let mut w = admit(&base).args(["run", "--name", "waits", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, "exit:0").stderr(Stdio::piped()).spawn().unwrap();
    let claimed = || std::fs::read_dir(base.join("ledger")).map_or(false, |d| d.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".want")));
    for _ in 0..250 {
        if claimed() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(claimed(), "the waiting request left no claim");
    std::thread::sleep(admit::OUTSIDE_RECHECK + std::time::Duration::from_millis(500));
    let gone = w.try_wait().unwrap();
    let _ = w.kill();
    let o = w.wait_with_output().unwrap();
    assert_eq!(gone, None, "refused instead of waiting: {}", String::from_utf8_lossy(&o.stderr));
    let _ = std::fs::remove_dir_all(&base);
}

/// THE TRINITY, rule 3 (2026-12-20): the same wait, under `wait-limit-s 1`, gives up: exit 4, said first, and its
/// claim gone with it (it keeps nothing). Paid: a build waited 6 min and more for memory no job of the door held.
#[test]
fn a_wait_gives_up_at_its_limit_and_keeps_nothing() {
    let Some((ram, swap, _)) = admit::machine_memory() else { return };
    let total = ram + swap;
    let base = std::env::temp_dir().join(format!("admit-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let me = me();
    std::fs::write(base.join("machine.conf"), format!("floor-mb {}\nwait-limit-s 1\n", total - 64)).unwrap();
    let began = std::time::Instant::now();
    let o = admit(&base).args(["run", "--name", "waits", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, "exit:0").output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(4), "{err}");
    assert!(err.contains("gave up after 1 s of waiting (wait-limit-s"), "{err}");
    // Woken by its limit, never by a later recheck: the limit is the kernel timer of the wait itself.
    assert!(began.elapsed() < std::time::Duration::from_secs(1) + admit::OUTSIDE_RECHECK, "{:?}", began.elapsed());
    let claims = std::fs::read_dir(base.join("ledger")).map_or(0, |d| d.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".want")).count());
    assert_eq!(claims, 0, "the waiter gave up but kept its claim");
    let _ = std::fs::remove_dir_all(&base);
}

/// 2026-12-13: a bench step was cut at its limit while its build only waited at the door. The waiting request
/// writes `wait <id> <ms>` to the report its caller named; refused at once, it writes nothing.
#[test]
fn a_request_that_waits_says_so_in_the_report_its_caller_named() {
    let Some((ram, swap, _)) = admit::machine_memory() else { return };
    let total = ram + swap;
    let base = std::env::temp_dir().join(format!("admit-report-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let report = base.join("waits");
    let me = me();
    std::fs::write(base.join("machine.conf"), format!("floor-mb {total}\n")).unwrap();
    let o = admit(&base).args(["run", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, "exit:0").env(admit::WAIT_REPORT_VAR, &report).output().unwrap();
    assert_eq!(o.status.code(), Some(4));
    assert!(!report.exists(), "refused at once: no wait to report");
    std::fs::write(base.join("machine.conf"), format!("floor-mb {}\n", total - 64)).unwrap();
    let mut w = admit(&base).args(["run", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, "exit:0").env(admit::WAIT_REPORT_VAR, &report).stderr(Stdio::piped()).spawn().unwrap();
    let said = || std::fs::read_to_string(&report).unwrap_or_default();
    for _ in 0..250 {
        if !said().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = w.kill();
    let _ = w.wait();
    let l = said();
    assert!(l.starts_with("wait ") && l.ends_with('\n') && l.lines().count() == 1, "{l:?}");
    assert!(admit::decide::waited_ms(&l, u64::MAX / 2) > 0, "{l:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// 2026-12-23: a lease replaced by its owner stayed in the ledger for hours, its keeper alive because another program
/// held a copy of its job. The keeper ends with its holder by itself: here nothing but the pipe is closed.
#[test]
fn a_lease_keeper_ends_when_its_holder_is_gone() {
    let piped = std::process::Stdio::piped;
    let mut keeper = Command::new(env!("CARGO_BIN_EXE_admit")).arg("keep-lease").stdin(piped()).stdout(piped()).spawn().unwrap();
    let mut out = keeper.stdout.take().unwrap();
    let (said, ended) = std::sync::mpsc::channel();
    // The keeper's own output closes when it ends: an event, never a look at its state.
    std::thread::spawn(move || said.send(std::io::copy(&mut out, &mut std::io::sink())));
    assert!(ended.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "the keeper ended while its holder lives");
    drop(keeper.stdin.take());
    let gone = ended.recv_timeout(std::time::Duration::from_secs(10)).is_ok();
    let _ = keeper.kill();
    let _ = keeper.wait();
    assert!(gone, "the keeper outlives its holder: its lease would stay in the ledger");
}

/// 2026-12-23: the linker had dropped the mark from the sentinel; `admit status` called the new one old. Sabotage: the
/// sentinel's `carry` removed.
#[test]
fn every_admit_program_carries_the_same_build_mark_in_its_file() {
    let of = |file: &str| admit::build_of(std::path::Path::new(file));
    let mine = of(env!("CARGO_BIN_EXE_admit"));
    assert!(mine.is_some_and(|m| m > 0), "admit carries no mark");
    assert_eq!(of(env!("CARGO_BIN_EXE_admit-sentinel")), mine, "the sentinel's file says another build, or none");
}

/// 2026-12-17: an old sentinel ran on for days beside the new one, and nothing said so. Here the old one is this test
/// binary under the sentinel's name (no mark, like every admit from before marks); a program of THIS build is not named.
#[cfg(not(target_os = "macos"))]
#[test]
fn an_older_admit_left_running_is_named_by_status() {
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("admit-older-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("machine.conf"), "floor-mb 0\n").unwrap();
    let old = base.join(format!("admit-sentinel{}", std::env::consts::EXE_SUFFIX));
    // Unix: a second NAME of this binary, never a copy. A file just written cannot be started while any test beside this
    // one is between its fork and its exec (it still holds the writing handle): "Text file busy", CI of 2026-12-27.
    #[cfg(unix)]
    std::fs::hard_link(me(), &old).unwrap();
    #[cfg(windows)]
    std::fs::copy(me(), &old).unwrap();
    let mark = base.join("up");
    let mut left = Command::new(&old).args(&role_args(&old)[1..]).env(ROLE, format!("yield:{}", mark.display())).stdout(Stdio::null()).spawn().unwrap();
    let mut current = Command::new(env!("CARGO_BIN_EXE_admit")).arg("keep-lease").stdin(Stdio::piped()).spawn().unwrap();
    for _ in 0..500 {
        if mark.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let o = admit(&base).arg("status").output().unwrap();
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    for c in [&mut left, &mut current] {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = std::fs::remove_dir_all(&base);
    assert!(said.contains(&format!("admit-sentinel (pid {}) runs an OLDER build", left.id())), "{said}");
    assert!(!said.contains(&format!("(pid {})", current.id())), "a program of this build is not old: {said}");
}

/// 2026-12-17: a fake PC lease whose release failed ended anyway and left 5.5 GB uncounted. A more important
/// request asks the lease; its release (here: exit 3) fails; the lease says so and STAYS held, the asker waits on.
#[test]
fn a_lease_whose_release_fails_stays_held() {
    a_lease_is_asked_by("2");
}

/// A request that matters no more than the lease asks it at once when no job works: 2026-12-23, it waited for an idle
/// window first (60 s, here the default), and for ever when the lease was another account's.
#[test]
fn a_lease_is_asked_at_once_when_nothing_works() {
    a_lease_is_asked_by("0");
}

fn a_lease_is_asked_by(priority: &str) {
    let Some(left) = admit::memory_left_mb() else { return };
    let base = std::env::temp_dir().join(format!("admit-lease-{priority}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("machine.conf"), "floor-mb 0\nwait-report-s 0\n").unwrap();
    let me = me();
    let log = base.join("hold.err");
    // The release command inherits the role: this test binary exiting 3.
    let mut hold = admit(&base)
        .args(["hold", "--name", "disk", "--mb", "2000", "--"])
        .args(role_args(&me))
        .env(ROLE, "exit:3")
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let said = || std::fs::read_to_string(&log).unwrap_or_default();
    let until = |what: &str| {
        for _ in 0..400 {
            if said().contains(what) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    };
    assert!(until("holds 2000 MB"), "lease not registered: {}", said());
    let jobs = String::from_utf8(admit(&base).arg("jobs").output().unwrap().stdout).unwrap();
    assert!(!jobs.contains("disk"), "a lease listed as running work: {jobs}");
    // Fits only once the lease's 2000 MB come back: the lease (rank 0) is asked by this request.
    let asker_max = (left + 1_000).to_string();
    let mut asker = admit(&base).args(["run", "--name", "asker", "--priority", priority, "--max", &asker_max, "--"]).args(role_args(&me)).env(ROLE, "exit:0").stderr(Stdio::null()).spawn().unwrap();
    let kept = until("the lease stays held");
    let alive = hold.try_wait().unwrap().is_none();
    let _ = asker.kill();
    let _ = asker.wait();
    let _ = hold.kill();
    let _ = hold.wait();
    assert!(kept && alive, "a failed release ended the lease: {}", said());
    let _ = std::fs::remove_dir_all(&base);
}

fn me() -> PathBuf {
    std::env::current_exe().unwrap()
}

fn role_args<'a>(me: &'a Path) -> [&'a str; 5] {
    [me.to_str().unwrap(), "--exact", "role", "--quiet", "--nocapture"]
}

#[test]
fn the_program_is_the_same_door() {
    let base = machine("admit-cli", "floor-mb 0\n");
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
    // A command killed by a signal is said, with the shell's code: never a silent 1 (2026-12-22, QEMU on a runner).
    #[cfg(unix)]
    {
        let o = admit(&base).args(["run", "--name", "crasher", "--max", "256", "--"]).args(role_args(&me)).env(ROLE, "abort").output().unwrap();
        assert_eq!(o.status.code(), Some(134), "{}", String::from_utf8_lossy(&o.stderr));
        assert!(String::from_utf8_lossy(&o.stderr).contains("admit: crasher: killed by signal 6 (exit 134)"), "{}", String::from_utf8_lossy(&o.stderr));
    }
    // --cores: the range is decided by the same door and told in ADMIT_CORES; a bad range is usage, the impossible
    // refused by name (exit 4).
    let o = admit(&base).args(["run", "--max", "256", "--cores", "1-1", "--cores-var", "MY_JOBS", "--"]).args(role_args(&me)).env(ROLE, "cores:1").output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(admit(&base).args(["run", "--max", "256", "--cores", "0", "--"]).args(role_args(&me)).output().unwrap().status.code(), Some(2));
    let o = admit(&base).args(["run", "--max", "256", "--cores", "100000", "--"]).args(role_args(&me)).output().unwrap();
    assert_eq!(o.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&o.stderr).contains("asks at least 100000 cores"), "{}", String::from_utf8_lossy(&o.stderr));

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

/// No machine file: the floor is sized on THIS machine's RAM (`default_floor_mb`), never refused, never a fixed
/// 3072 that a 2 GB machine could never pass (every job refused, even 64 MB: measured on a fresh 2 GB install).
#[test]
fn without_a_machine_file_the_floor_is_sized_on_this_machine() {
    let base = std::env::temp_dir().join(format!("admit-nofile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let out = admit(&base).arg("status").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let floor = admit::decide::default_floor_mb(admit::machine_memory().map(|(ram, _, _)| ram));
    assert!(out.status.success(), "no machine file is never an error: {}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains(&format!("floor {floor} MB")), "floor sized on this machine ({floor} MB): {text}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Linux: the job lives in its own systemd scope, outside the service that started `admit run`. Stopping that service
/// stops the job and frees its room (2026-12-22: the job went on, the next one waited 600 s for its place), and so does
/// restarting it (2027-01-01: the first job lived on beside the second). Asked for
/// (CI job with ADMIT_REQUIRE_CEILING), like every test of a real scope.
#[cfg(target_os = "linux")]
#[test]
fn stopping_the_service_stops_the_job_it_started() {
    if std::env::var_os("ADMIT_REQUIRE_CEILING").is_none() {
        eprintln!("not measured: needs root and systemd (ADMIT_REQUIRE_CEILING=1)");
        return;
    }
    let base = machine("admit-service", "floor-mb 0\n");
    let (unit, mark) = (format!(r"admit-service\x2d{}", std::process::id()), base.join("started"));
    // The name carries an escape, like every service a desktop makes of an autostart entry (2026-12-27).
    let env = |k: &str, v: String| format!("--setenv={k}={v}");
    // An ordinary account has its own manager: the same rule, one manager lower.
    let root = std::fs::read_to_string("/proc/self/status").unwrap().lines().any(|l| l.starts_with("Uid:\t0\t"));
    let manager = if root { "--system" } else { "--user" };
    let systemctl = |verb: &str| Command::new("systemctl").args([manager, verb, &unit]).status().unwrap().success();
    let started = Command::new("systemd-run")
        .args([manager, "--quiet", "--collect", &format!("--unit={unit}")])
        .arg(env("ADMIT_MACHINE_CONF", base.join("machine.conf").display().to_string()))
        .arg(env("ADMIT_LEDGER", base.join("ledger").display().to_string()))
        .arg(env(ROLE, format!("deaf:{}", mark.display())))
        .arg(env!("CARGO_BIN_EXE_admit"))
        .args(["run", "--name", "served", "--max", "64", "--"])
        .args(role_args(&me()))
        .status()
        .unwrap();
    assert!(started.success(), "the service did not start");
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let t = std::time::Instant::now();
        while !done() {
            assert!(t.elapsed().as_secs() < 20, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    until("the job never started", &|| mark.exists());
    let served = || String::from_utf8_lossy(&admit(&base).arg("status").output().unwrap().stdout).matches("served").count();
    let one = served();
    std::fs::remove_file(&mark).unwrap();
    assert!(systemctl("restart"));
    until("the restarted service never started its job again", &|| mark.exists());
    until("the job outlived the restart of its service", &|| served() == one);
    let asked = std::time::Instant::now();
    assert!(systemctl("stop"));
    until("the job outlived its service: its room is held by nobody", &|| served() == 0);
    assert!(asked.elapsed().as_secs() < 20, "a job deaf to SIGTERM held its room for {:?}", asked.elapsed());
    let _ = std::fs::remove_dir_all(&base);
}

/// Nobody reads what the door says any more (a caller that ended, `| head`): the line is lost, the end is not. Paid on
/// 2027-01-01: the thread that saw the command die panicked while saying it, and `admit run` waited for an hour and a half.
#[cfg(unix)]
#[test]
fn an_end_nobody_listens_to_is_still_told() {
    let base = machine("admit-deaf", "floor-mb 0\n");
    let (unread, gone) = std::io::pipe().unwrap();
    drop(unread);
    let mut c = admit(&base);
    c.args(["run", "--name", "crasher", "--max", "256", "--"]).args(role_args(&me())).env(ROLE, "abort");
    let mut c = c.stdout(Stdio::null()).stderr(gone).spawn().unwrap();
    let began = std::time::Instant::now();
    let ended = loop {
        if let Some(s) = c.try_wait().unwrap() {
            break Some(s);
        }
        if began.elapsed().as_secs() >= 8 {
            c.kill().unwrap();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let _ = std::fs::remove_dir_all(&base);
    assert_eq!(ended.and_then(|s| s.code()), Some(134), "the end of a killed command, told to nobody");
}
