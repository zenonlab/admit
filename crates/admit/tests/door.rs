//! The door on the real OS: a refusal by addition, a running job counted by the next door, a kernel ceiling
//! that stops a job over it (and lets one under it finish), waiting that ends when a holder exits.
//! The children are THIS test binary, run as `eater` with a role in ADMIT_TEST_ROLE.

use std::io::Read;
use std::process::{Command, Stdio};

const ROLE: &str = "ADMIT_TEST_ROLE";

/// The child's body: `eat:<MB>` commits and touches that much then exits 0; `hold` waits for stdin's end.
#[test]
fn eater() {
    match std::env::var(ROLE).as_deref() {
        Ok(r) if r.starts_with("eat:") => {
            let mb: usize = r[4..].parse().unwrap();
            // Every job learns the ceiling it was given (and, on Windows, WSL would see it too).
            let ceiling: u64 = std::env::var(admit::CEILING_VAR).expect("ceiling told").parse().unwrap();
            assert!(ceiling >= 64, "{ceiling}");
            if cfg!(windows) {
                assert!(std::env::var("WSLENV").unwrap_or_default().split(':').any(|e| e == admit::CEILING_VAR), "not handed to WSL");
            }
            let mut v: Vec<u8> = Vec::new();
            if v.try_reserve_exact(mb << 20).is_err() {
                std::process::exit(3);
            }
            v.resize(mb << 20, 1);
            assert_eq!(v[v.len() / 2], 1);
        }
        Ok(r) if r.starts_with("cores:") => {
            // `cores:<given>:<priority>:<outer class>`: told its cores, and weighed by the kernel for its rank (never
            // capped). <outer class> = the class the test itself runs at (0 = none read): a nested job never runs
            // above the lowest class of its parent jobs (measured 17/12: rank 2 inside forge's rank-1 job = BelowNormal).
            let (given, rest) = r[6..].split_once(':').unwrap();
            let (prio, outer) = rest.split_once(':').unwrap();
            let outer: u32 = outer.parse().unwrap();
            let _ = outer;
            // macOS: no weight exists to read (declared in DESIGN.md section 10), the rank is only parsed.
            let prio: u8 = prio.parse().unwrap();
            let _ = prio;
            assert_eq!(std::env::var(admit::CORES_VAR).ok().as_deref(), Some(given), "cores not told");
            assert_eq!(std::env::var("ADMIT_TEST_JOBS").ok().as_deref(), Some(given), "the caller's own job-count variable not told");
            #[cfg(windows)]
            {
                // What admit sets: the class written in THIS process's own job (innermost), read by the process itself.
                // ⚠️ Never the effective class: it depends on the jobs ABOVE (a forge job locally, the runner's job on
                // CI: 2026-12-17 the hosted runner ran rank 1 at Normal), which admit neither owns nor promises.
                unsafe extern "system" {
                    fn QueryInformationJobObject(job: isize, class: i32, info: *mut u8, len: u32, ret: *mut u32) -> i32;
                }
                // JOBOBJECT_BASIC_LIMIT_INFORMATION (class 2), 64 bytes on 64-bit: LimitFlags at 16, PriorityClass at 56.
                let mut b = [0u8; 64];
                // SAFETY: NULL job = the calling process's job; a local buffer of the size given.
                let ok = unsafe { QueryInformationJobObject(0, 2, b.as_mut_ptr(), 64, std::ptr::null_mut()) };
                assert_ne!(ok, 0, "the eater is in no job");
                let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
                assert_ne!(word(16) & 0x20, 0, "the job sets no priority class");
                assert_eq!(word(56), admit::decide::cores::windows_priority_class(prio), "the job's priority class is not its rank's");
            }
            #[cfg(target_os = "linux")]
            if let Some(scope) = std::fs::read_to_string("/proc/self/cgroup").ok().and_then(|c| c.lines().find_map(|l| l.strip_prefix("0::").map(str::to_string))).filter(|p| p.contains("admit-")) {
                let w = std::fs::read_to_string(format!("/sys/fs/cgroup{scope}/cpu.weight")).expect("scope weight readable");
                assert_eq!(w.trim(), admit::decide::cores::linux_cpu_weight(prio).to_string(), "the scope's CPUWeight is not its rank's");
            }
            if cfg!(windows) {
                assert!(std::env::var("WSLENV").unwrap_or_default().split(':').any(|e| e == admit::CORES_VAR), "cores not handed to WSL");
            }
        }
        // `nest`: started inside a door job holding cores, starts a build of its own WITHOUT waiting.
        Ok("nest") => {
            let me = std::env::current_exe().unwrap();
            let req = admit::Request { name: "nested", max_mb: 64, priority: 1, cores: Some((1, 64)), wait: false, ..Default::default() };
            // Alive until its ledger line is read: a job that already ended has left the ledger (macOS red, 19/12).
            let mut j = admit::run(&req, &me, |c| {
                child("hold")(c);
                c.stdin(Stdio::piped());
            })
            .expect("a build started from inside a door job was refused its parent's cores");
            let parent: u32 = std::env::var(admit::CORES_VAR).unwrap().parse().unwrap();
            assert_eq!(j.hold().cores(), Some(parent));
            assert!(admit::running().iter().any(|r| r.name == "nested" && r.cores.is_none()), "a nested job's cores counted twice, or its line is absent: {:?}", admit::running().iter().map(|r| (r.name.clone(), r.cores)).collect::<Vec<_>>());
            drop(j.child().stdin.take());
            assert!(j.wait().unwrap().success());
        }
        // `nest-mem`: inside a door job that may still take almost all memory left, asks 1 GB WITHOUT waiting.
        Ok("nest-mem") => {
            let me = std::env::current_exe().unwrap();
            let req = admit::Request { name: "nested memory", max_mb: 1_000, wait: false, ..Default::default() };
            let mut j = admit::run(&req, &me, |c| {
                c.args(["--exact", "eater", "--test-threads=1", "--quiet"]).env(ROLE, "eat:1").stdout(Stdio::null()).stderr(Stdio::null());
            })
            .expect("a request counted its own parent door job, whose ceiling already holds it");
            assert!(j.wait().unwrap().success());
        }
        // Lockstep with its owner: each byte read is one act, each act is answered by one byte. `s` = 16 MB more, kept;
        // `o` = 48 MB more asked and given back, whether the kernel refused them or not.
        Ok("steps") => {
            let mut kept: Vec<Vec<u8>> = Vec::new();
            let mut act = [0u8; 1];
            while std::io::stdin().read_exact(&mut act).is_ok() {
                let mb = if act[0] == b's' { 16 } else { 48 };
                let mut v: Vec<u8> = Vec::new();
                let got = v.try_reserve_exact(mb << 20).is_ok();
                if act[0] == b's' {
                    if !got {
                        std::process::exit(3);
                    }
                    v.resize(mb << 20, 1);
                    kept.push(v);
                }
                // 🛑 The stream itself: the harness captures print! and eprintln!.
                std::io::Write::write_all(&mut std::io::stderr(), b".").unwrap();
            }
            assert!(kept.iter().all(|v| v[v.len() / 2] == 1));
        }
        // Asks the door for that much and waits for it (ended by its test: its claim goes with it).
        Ok(r) if r.starts_with("ask:") => {
            let me = std::env::current_exe().unwrap();
            let _ = admit::run(&req("asker", r[4..].parse().unwrap(), true), &me, child("eat:1"));
        }
        Ok("hold") => {
            let mut s = String::new();
            let _ = std::io::stdin().read_to_string(&mut s);
        }
        _ => {}
    }
}

/// The class this test process runs at (a forge job imposes its own), handed to the cores children.
fn outer_class() -> u32 {
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn GetPriorityClass(h: isize) -> u32;
        }
        // SAFETY: the pseudo-handle of this process.
        unsafe { GetPriorityClass(GetCurrentProcess()) }
    }
    #[cfg(not(windows))]
    0
}

/// The owner's watch, as `admit run` and forge do it: woken by a ledger write (an ask IS one), never a fixed look;
/// bounded by `most` (a test never hangs). The wake is set BEFORE the look, so a write between them is never lost.
fn asked_within(hold: &admit::Hold, most: std::time::Duration) -> Option<String> {
    let until = std::time::Instant::now() + most;
    loop {
        let wake = admit::LedgerWake::new();
        let who = hold.asked_to_yield();
        let left = until.saturating_duration_since(std::time::Instant::now());
        if who.is_some() || left.is_zero() {
            return who;
        }
        wake.wait(&[], left);
    }
}

fn child(role: &str) -> impl FnOnce(&mut Command) + use<> {
    let role = role.to_string();
    move |c: &mut Command| {
        c.args(["--exact", "eater", "--test-threads=1", "--quiet"]).env(ROLE, role).stdout(Stdio::null()).stderr(Stdio::null());
    }
}

fn req(name: &str, max_mb: u64, wait: bool) -> admit::Request<'_> {
    admit::Request { name, max_mb, wait, ..Default::default() }
}

/// The case the door test is in, read by its watchdog.
static CASE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
fn case(n: u32) {
    CASE.store(n, std::sync::atomic::Ordering::Relaxed);
}

/// A door test NEVER hangs in silence: past `WATCHDOG` it names the case it is in and the ledger, then ends red.
/// 2026-12-17: the root + ceiling CI job sat 10 minutes in this test and was cancelled, case unknown; the same
/// test passes in 8 s on a 12-core machine. DECLARED time (undecidable: a waiting request and a stuck one look
/// alike from outside); 120 s = 14 times the measured run, under the job's 10-minute limit.
const WATCHDOG: std::time::Duration = std::time::Duration::from_secs(120);
fn watchdog(ledger: std::path::PathBuf) {
    std::thread::spawn(move || {
        std::thread::sleep(WATCHDOG);
        let entries: Vec<String> = std::fs::read_dir(&ledger).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        // 🛑 Written to the stream itself: eprintln! is captured by the test harness and lost at exit.
        let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("door test HUNG in case {} after {WATCHDOG:?}; ledger: {entries:?}\n", CASE.load(std::sync::atomic::Ordering::Relaxed)).as_bytes());
        std::process::exit(101);
    });
}

#[test]
fn door() {
    let base = std::env::temp_dir().join(format!("admit-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let conf = base.join("machine.conf");
    // A 1 s idle window: case 10 measures idleness without a minute's wait; a 1 s grace: case 14 sees a job that
    // never answers stopped by the door without a minute's wait.
    std::fs::write(&conf, "floor-mb 0\nidle-window-s 1\nwait-report-s 0\nyield-grace 1\n").unwrap();
    // SAFETY: set once, before any thread of this test reads them; `eater` never reads them.
    unsafe {
        std::env::set_var("ADMIT_MACHINE_CONF", &conf);
        std::env::set_var("ADMIT_LEDGER", base.join("ledger"));
        // Tests decide at the door: a forge that runs them inside a door job hands down ADMIT_CORES (nested).
        std::env::remove_var(admit::CORES_VAR);
    }
    watchdog(base.join("ledger"));
    let me = std::env::current_exe().unwrap();
    // The default a caller extends is the SAFE one: a heavy job waits, declares no cores, asks no WSL unit.
    let d = admit::Request::default();
    assert!(d.wait && d.cores.is_none() && d.cores_vars.is_empty() && d.wsl_unit.is_none() && !d.yields, "{d:?}");
    let left = admit::memory_left_mb().expect("memory left readable on every supported OS");
    assert!(left > 2_500, "test needs 2.5 GB free, has {left} MB");

    case(1);
    // 1. Refusal by addition: asking more than the machine has.
    match admit::run(&req("too big", left + 1_000_000, false), &me, child("eat:1")) {
        Err(admit::Error::Refused(r)) => assert!(r.to_string().contains("asked"), "{r}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a job bigger than the machine started"),
    }

    case(2);
    // 2. A running job is counted by the next door (its whole ceiling minus its use).
    let mut holder = admit::run(&req("holder", 2_000, false), &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("holder admitted");
    let held = admit::holders(&admit::settings().unwrap());
    assert!(held.iter().any(|h| h.name.starts_with("holder") && h.max_mb == 2_000), "{held:?}");
    // 2b. What a job writes OUTSIDE its processes (a RAM disk) counts too: a small ceiling with a beside part
    //     bigger than the machine is refused, and an admitted one is held as ceiling + beside.
    match admit::run(&admit::Request { beside_mb: left + 1_000_000, ..req("beside", 64, false) }, &me, child("eat:1")) {
        Err(admit::Error::Refused(r)) => assert!(r.to_string().contains("asked"), "{r}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a job started although what it writes beside could not fit"),
    }
    let mut beside = admit::run(&admit::Request { beside_mb: 300, ..req("beside", 64, false) }, &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("beside admitted");
    let held = admit::holders(&admit::settings().unwrap());
    assert!(held.iter().any(|h| h.name.starts_with("beside") && h.max_mb == 364), "beside part not held: {held:?}");
    drop(beside.child().stdin.take());
    assert!(beside.wait().unwrap().success());
    drop(beside);
    // 2c. A job whose memory lives in a WSL unit (Windows): its use is that unit's, read at each decision, never
    //     its own process's; unreadable (no such distribution) = counted WHOLE, never its few MB. Its mark
    //     leaves with it. A bad name is refused before anything starts; elsewhere the option is refused.
    let wsl = |u: &'static str| admit::Request { wsl_unit: Some(u), ..req("wsl", 64, false) };
    if cfg!(windows) {
        assert!(matches!(admit::run(&wsl("d/u;x"), &me, child("eat:1")), Err(admit::Error::Os(_))), "a bad wsl unit name started");
        let mut w = admit::run(&wsl("admit-no-such-distro/unit"), &me, |c| {
            child("hold")(c);
            c.stdin(Stdio::piped());
        })
        .expect("wsl job admitted");
        let marks = || std::fs::read_dir(base.join("ledger")).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "wsl")).count();
        assert_eq!(marks(), 1, "wsl mark not written");
        let held = admit::holders(&admit::settings().unwrap());
        let h = held.iter().find(|h| h.name.starts_with("wsl")).expect("wsl job held");
        assert_eq!(h.used_mb, None, "an unreadable wsl unit must be counted whole, not by its own process: {h:?}");
        drop(w.child().stdin.take());
        assert!(w.wait().unwrap().success());
        drop(w);
        assert_eq!(marks(), 0, "wsl mark left after the job");
    } else {
        assert!(matches!(admit::run(&wsl("d/u"), &me, child("eat:1")), Err(admit::Error::Os(_))), "a wsl unit accepted off Windows");
    }
    let now = admit::memory_left_mb().unwrap();
    match admit::run(&req("squeezed", now.saturating_sub(1_000), false), &me, child("eat:1")) {
        Err(admit::Error::Refused(r)) => assert!(r.to_string().contains("holder"), "{r}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a job started although the holder's ceiling did not fit beside it"),
    }

    case(3);
    // 3. Waiting ends when the holder exits; the same job is then admitted.
    let stdin = holder.child().stdin.take().unwrap();
    let t = std::thread::spawn(move || {
        let mut j = admit::run(&req("waiter", 200, true), std::env::current_exe().unwrap(), child("eat:1")).expect("admitted after the holder ended");
        j.wait().unwrap().success()
    });
    drop(stdin);
    assert!(holder.wait().unwrap().success());
    drop(holder);
    assert!(t.join().unwrap());

    case(4);
    // 4. The kernel ceiling: over it the job is stopped, under it the job ends well.
    let mut over = admit::run(&req("over", 64, false), &me, child("eat:400")).expect("admitted");
    let enforced = over.ceiling_enforced();
    // Windows always; Linux where the CI runs it as root under systemd (ADMIT_REQUIRE_CEILING): never optional there.
    assert!(enforced || !(cfg!(windows) || std::env::var_os("ADMIT_REQUIRE_CEILING").is_some()), "kernel ceiling missing where it is promised");
    let over_ok = over.wait().unwrap().success();
    if enforced {
        assert!(!over_ok, "a job went past its kernel ceiling");
    } else {
        eprintln!("admit: no kernel ceiling on this machine (declared): over-ceiling job ended {over_ok}");
    }
    // "Whatever fits" between 500 MB and 1 200 MB: on any test machine that is the whole 1 200 (room is GBs).
    let mut under = admit::run(&admit::Request { min_mb: Some(500), ..req("under", 1_200, false) }, &me, child("eat:400")).expect("admitted");
    assert_eq!(under.hold().max_mb(), 1_200, "fit gave less than the room allows");
    let ended = under.wait().unwrap();
    assert!(ended.success(), "a job under its ceiling failed: {ended}, peak {:?} MB, memory left {:?} MB", under.hold().peak_mb(), admit::memory_left_mb());
    case(5);
    // 5. The peak, as the kernel counts it: Windows keeps it after the exit (Linux only while the job runs),
    //    the REFUSED try included (measured 06/12/2026: eat 300 under 64 => peak 301): peak > ceiling = it hit it.
    if cfg!(windows) {
        let (u, o) = (under.hold().peak_mb().expect("peak of a finished job"), over.hold().peak_mb().expect("peak"));
        assert!((390..=1_200).contains(&u) && o > 64 && under.hold().hit_ceiling() == Some(false) && over.hold().hit_ceiling() == Some(true), "kernel peaks wrong: under {u} MB (ate 400), over {o} MB (ceiling 64: the refused try must show)");
    }

    drop(over);
    drop(under);

    case(6);
    // 6. The relay: a build that yields (priority 1) holds room a more important job (priority 2) needs. The
    //    newcomer asks it to give way, holds its claim against a less important sneak, starts once the build
    //    stopped, and the build starts again by itself after it (its owner restarts it with `wait`).
    let mut build = admit::run(&admit::Request { priority: 1, yields: true, ..req("build", 1_000, false) }, &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("build admitted");
    assert!(build.hold().asked_to_yield().is_none(), "asked before anyone needed room");
    let left = admit::memory_left_mb().unwrap();
    let owner = std::thread::spawn(move || {
        let me = std::env::current_exe().unwrap();
        let who = asked_within(build.hold(), std::time::Duration::from_millis(10000));
        let who = who.expect("the build was never asked to give way");
        let sneak = match admit::run(&req("sneak", 300, false), &me, child("eat:1")) {
            Err(admit::Error::Refused(r)) => r.to_string(),
            Err(e) => panic!("{e}"),
            Ok(_) => "started".to_string(),
        };
        drop(build.child().stdin.take());
        assert!(build.wait().unwrap().success());
        drop(build);
        let mut again = admit::run(&admit::Request { priority: 1, yields: true, ..req("build", 1_000, true) }, &me, child("eat:1")).expect("the build starts again after the relay");
        (who, sneak, again.wait().unwrap().success())
    });
    let mut ai = admit::run(&admit::Request { priority: 2, ..req("ai answer", left - 700, true) }, &me, child("eat:1")).expect("the important job got the room");
    assert!(ai.wait().unwrap().success());
    drop(ai);
    let (who, sneak, again) = owner.join().unwrap();
    assert_eq!(who, "ai answer");
    assert!(sneak.contains("ai answer (waiting, priority 2)"), "a less important newcomer took the room promised to a waiting job: {sneak}");
    assert!(again, "the build that gave way did not end well after starting again");

    case(7);
    // 7. A more important request's CLAIM alone, no job running: a waiting request waits for that claim to go
    //    (the important one started or gave up), never refused at once. 08/12/2026: refused on the macOS CI,
    //    because only job ends woke a waiter. The ledger change wakes it (kernel watch), never a timer.
    let ledger = base.join("ledger");
    let staged = ledger.join(format!("{}.900.want", admit::ledger_identity()));
    let now = admit::memory_left_mb().unwrap();
    std::fs::write(&staged, format!("{} ^2n staged important\n", now.saturating_sub(300))).unwrap();
    let waiter = std::thread::spawn(move || {
        let me = std::env::current_exe().unwrap();
        admit::run(&admit::Request { priority: 1, ..req("after claim", 600, true) }, &me, child("eat:1")).map(|mut j| j.wait().unwrap().success())
    });
    // The waiter shows it waits by posting its own claim; bounded, a test never hangs.
    let claims = || std::fs::read_dir(&ledger).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "want")).count();
    let mut seen = false;
    for _ in 0..500 {
        if claims() >= 2 || waiter.is_finished() {
            seen = claims() >= 2;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::fs::remove_file(&staged).unwrap();
    match waiter.join().unwrap() {
        Ok(ok) => assert!(ok && seen, "the waiter never waited behind the claim (seen {seen})"),
        Err(e) => panic!("a request behind a claim alone was not kept waiting: {e}"),
    }

    case(8);
    // 8. CORES through the same door (DESIGN.md section 10): a build holding every usable core makes another build
    //    wait (refused here: no wait), never the human's job, which gets what it asked and reads it in ADMIT_CORES;
    //    a minimum above the machine is refused by name; the ledger says each job's cores.
    let usable = admit::machine_cores().expect("cores readable on every supported OS");
    let cores = |name, priority, min, max| admit::Request { priority, cores: Some((min, max)), cores_vars: &["ADMIT_TEST_JOBS"], ..req(name, 64, false) };
    let mut all = admit::run(&cores("all cores", 1, usable, usable), &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("a build of every core admitted on an idle door");
    assert_eq!(all.hold().cores(), Some(usable));
    assert!(admit::running().iter().any(|j| j.name == "all cores" && j.cores == Some(usable)), "the ledger lost the cores");
    match admit::run(&cores("second build", 1, 1, 1), &me, child("eat:1")) {
        Err(admit::Error::Cores(e)) => assert!(e.contains(&format!("hold {usable} of {usable}")) && e.contains("all cores"), "{e}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a second build was told cores a build as important already holds"),
    }
    let want = usable.min(4);
    // The child's own assertion is printed (libtest writes it on stdout): a red names which fact the job did not get.
    let told = child(&format!("cores:{want}:2:{}", outer_class()));
    let mut human = admit::run(&cores("human", 2, 1, 4), &me, |c| {
        told(c);
        c.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    })
    .expect("the human's job never waits for builds' cores");
    assert_eq!(human.hold().cores(), Some(want));
    assert!(human.wait().unwrap().success(), "the job did not read its cores in {}", admit::CORES_VAR);
    match admit::run(&cores("too many", 1, usable + 1, usable + 1), &me, child("eat:1")) {
        Err(admit::Error::Cores(e)) => assert!(e.contains(&format!("at least {} cores", usable + 1)) && e.contains(&format!("{usable} at most")), "{e}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a job asking more cores than the machine has started"),
    }
    drop(all.child().stdin.take());
    assert!(all.wait().unwrap().success());
    drop(all);
    // A build given fewer cores than it could use says so in the report its caller named; a full grant says nothing.
    if usable > 1 {
        let said = ledger.join("..").join(format!("admit-door-cores-{}", std::process::id()));
        // SAFETY of the test: the watchdog, the only other thread, never reads the environment.
        unsafe { std::env::set_var(admit::WAIT_REPORT_VAR, &said) };
        let mut most = admit::run(&cores("most cores", 1, usable - 1, usable - 1), &me, |c| {
            child("hold")(c);
            c.stdin(Stdio::piped());
        })
        .expect("a build admitted on an idle door");
        assert!(!said.exists(), "a full grant is no shortage");
        let mut few = admit::run(&cores("few cores", 1, 1, 64), &me, child("eat:1")).expect("one core is left");
        assert_eq!(few.hold().cores(), Some(1));
        assert!(few.wait().unwrap().success());
        unsafe { std::env::remove_var(admit::WAIT_REPORT_VAR) };
        assert_eq!(std::fs::read_to_string(&said).unwrap(), format!("cores 1 {usable}\n"));
        let _ = std::fs::remove_file(&said);
        drop(most.child().stdin.take());
        assert!(most.wait().unwrap().success());
    }
    // A background job (rank 0) once the build is gone: the whole machine, weighed lowest by the kernel.
    let mut bg = admit::run(&cores("background", 0, 1, usable), &me, child(&format!("cores:{usable}:0:{}", outer_class()))).expect("background admitted on an idle door");
    assert!(bg.wait().unwrap().success(), "the background job was not weighed for rank 0");
    // A build WAITING for cores wakes when the build of the same rank holding them dies, even killed with its hold
    // still alive (no ledger change): the kernel's exit of a holder at least as important is what it waits on.
    let mut holder = admit::run(&cores("holder build", 1, usable, usable), &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("holder admitted");
    let (tx, rx) = std::sync::mpsc::channel();
    let me2 = me.clone();
    std::thread::spawn(move || {
        let r = admit::run(&admit::Request { priority: 1, cores: Some((1, 1)), ..admit::Request { name: "waiting build", max_mb: 64, ..Default::default() } }, &me2, child("eat:1"));
        let _ = tx.send(r.map(|mut j| j.wait().is_ok_and(|s| s.success())).map_err(|e| e.to_string()));
    });
    assert!(rx.recv_timeout(std::time::Duration::from_millis(400)).is_err(), "a build started on cores a build as important holds");
    holder.child().kill().unwrap();
    match rx.recv_timeout(std::time::Duration::from_secs(20)) {
        Ok(Ok(true)) => {}
        other => panic!("the waiting build never woke at the holder's death: {other:?}"),
    }
    drop(holder);
    case(9);
    // 9. Nested: a build started from INSIDE a door job holding every core gets its parent's cores at once (it would
    //    otherwise wait for its own parent: forever), and its ledger line counts no core a second time.
    let mut parent = admit::run(&cores("parent build", 1, usable, usable), &me, |c| {
        child("nest")(c);
        c.arg("--nocapture").stderr(Stdio::inherit()); // its own words when it goes red
    })
    .expect("parent admitted");
    assert!(parent.wait().unwrap().success(), "the nested build waited, was refused, or was counted twice");

    case(10);
    // 10. IDLE (DESIGN.md section 12): a rank-2 job doing nothing that accepted it is asked to stop by a rank-0
    //     request that needs its room, once the kernel's processor time showed it quiet over the window; a busy
    //     job of rank 2 would never be. 2026-12-17: a VM idle between benches held a build 25 minutes.
    let mut vm = admit::run(&admit::Request { priority: 2, idle_stop: true, ..req("idle vm", 3_000, false) }, &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("idle vm admitted");
    // Processor time is the kernel's count of the job (Windows job object, Linux admit scope): without one (macOS, Linux
    // without systemd) nothing is ever called idle, and the request simply waits for the end.
    let measured = vm.ceiling_enforced();
    let left = admit::memory_left_mb().unwrap();
    let watcher = std::thread::spawn(move || {
        let who = asked_within(vm.hold(), std::time::Duration::from_millis(10000));
        drop(vm.child().stdin.take());
        let _ = vm.wait();
        drop(vm);
        who
    });
    // 2 GB more than fits beside the idle job's 3 GB, 1 GB less than is left once they come back (margin for a runner's
    // memory moving meanwhile; 2026-12-17 Linux CI: with 300 MB the request fitted at once, nobody was asked).
    let began = std::time::Instant::now();
    let mut low = admit::run(&admit::Request { priority: 0, ..req("background", left - 1_000, true) }, &me, child("eat:1")).expect("the idle job's room was given");
    let waited = began.elapsed();
    assert!(low.wait().unwrap().success());
    drop(low);
    let who = watcher.join().unwrap();
    if measured {
        assert_eq!(who.as_deref(), Some("background"), "the idle job was never asked to stop (the request waited {waited:?})");
    }

    case(14);
    // 14. NOTHING HOLDS THE ROOM FOREVER (2026-12-20): a job that never opted in to anything (no yields, no idle stop)
    //     and never reads an ask, idle, is stopped BY THE WAITING REQUEST through the kernel once the grace is over.
    //     Before: never asked at all, the request waited for its end.
    let mut stubborn = admit::run(&admit::Request { priority: 2, ..req("stubborn", 3_000, false) }, &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("stubborn job admitted");
    let measured = stubborn.ceiling_enforced();
    let left = admit::memory_left_mb().unwrap();
    let watcher = std::thread::spawn(move || {
        // Nobody here reads `asked_to_yield`. 10 s: idle window 1 s + grace 1 s, far within; past it the test ends it.
        let mut ended = None;
        for _ in 0..500 {
            if let Ok(Some(st)) = stubborn.child().try_wait() {
                ended = Some(st);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if ended.is_none() {
            drop(stubborn.child().stdin.take());
            let _ = stubborn.wait();
        }
        drop(stubborn);
        ended
    });
    let mut low = admit::run(&admit::Request { priority: 0, ..req("background", left - 1_000, true) }, &me, child("eat:1")).expect("the stubborn job's room was given");
    assert!(low.wait().unwrap().success());
    drop(low);
    let ended = watcher.join().unwrap();
    if measured {
        assert!(ended.is_some_and(|st| !st.success()), "a job that never opted in kept its room until the test ended it: {ended:?}");
    }

    case(12);
    // 12. NEEDED BY A LIVE JOB (DESIGN.md section 12): an idle job that a RUNNING job needs (its `.needs` mark) is
    //     never asked to stop, whoever waits; its room comes when the needer ends. 2026-12-17: the fake PC's disk
    //     lease, in use by its chain, was asked to go by a build that did not know it.
    let mut used = admit::run(&admit::Request { priority: 2, idle_stop: true, ..req("used disk", 3_000, false) }, &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("idle disk admitted");
    let measured = used.ceiling_enforced();
    let mut user = admit::run(&admit::Request { needs: &["used disk"], ..req("disk user", 64, false) }, &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("the disk's user admitted");
    let left = admit::memory_left_mb().unwrap();
    let watcher = std::thread::spawn(move || {
        // Twice the idle window: unneeded, it would be asked within it.
        let who = asked_within(used.hold(), std::time::Duration::from_millis(2000));
        drop(user.child().stdin.take());
        let _ = user.wait();
        drop(user);
        drop(used.child().stdin.take());
        let _ = used.wait();
        drop(used);
        who
    });
    let mut low = admit::run(&admit::Request { priority: 0, ..req("background", left - 1_000, true) }, &me, child("eat:1")).expect("room came when the needer ended");
    assert!(low.wait().unwrap().success());
    drop(low);
    let who = watcher.join().unwrap();
    if measured {
        assert_eq!(who, None, "a job a live job needs was asked to stop");
    }

    case(13);
    // 13. LINEAGE: a request from inside a door job never counts that job (nor any ancestor): its memory is already
    //     inside their ceiling. 2026-12-17: a build started by a test under `forge test` waited for its own
    //     grandparent's room, forever.
    let left = admit::memory_left_mb().unwrap();
    let mut parent = admit::run(&req("parent memory", left - 500, false), &me, child("nest-mem")).expect("parent admitted");
    assert!(parent.wait().unwrap().success(), "the nested request counted its own parent (refused)");
    drop(parent);

    case(11);
    // 11. A LEASE: memory held outside any process (a disk image in a RAM disk) is registered without waiting
    //     and counted as held, whole, by every door.
    let lease = admit::run(&admit::Request { lease: true, ..req("disk image", 900, false) }, &me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("a lease is registered without asking room");
    let s = admit::settings().unwrap();
    let h = admit::holders(&s).into_iter().find(|h| h.name.starts_with("disk image (lease")).expect("the lease is not counted");
    assert_eq!((h.max_mb, h.used_mb), (900, Some(900)), "a lease counts its memory as held, whole");
    drop(lease);

    case(14);
    grows(&me, &base.join("ledger"));
    let _ = std::fs::remove_dir_all(&base);
}

/// 14. A RUNNING job near its ceiling is given the room nobody holds, instead of being stopped there and started again
///     (DESIGN.md section 12); never the room a waiting request that matters as much was promised.
fn grows(me: &std::path::Path, ledger: &std::path::Path) {
    let mut job = admit::run(&req("grows", 128, false), me, |c| {
        child("steps")(c);
        c.stdin(Stdio::piped()).stderr(Stdio::piped());
    })
    .expect("admitted");
    let mut to = job.child().stdin.take().unwrap();
    let mut from = job.child().stderr.take().unwrap();
    let mut act = |what: &[u8]| {
        for b in what {
            std::io::Write::write_all(&mut to, &[*b]).unwrap();
            from.read_exact(&mut [0u8; 1]).expect("the job died at its ceiling");
        }
    };
    let held = |max: u64| {
        let all = admit::holders(&admit::settings().unwrap());
        assert!(all.iter().any(|h| h.name.starts_with("grows") && h.max_mb == max), "the door does not count {max} MB: {all:?}");
    };
    act(b"sss");
    assert_eq!(job.hold().grow(None), None, "far from its ceiling, nothing to give");
    act(b"ssss");
    let measured = job.ceiling_enforced();
    if cfg!(windows) {
        // A refusal by the kernel under the ceiling that goes away stays known: its peak is under the next one.
        act(b"o");
        assert_eq!(job.hold().hit_ceiling(), Some(true));
    }
    let got = job.hold().grow(None);
    if measured {
        assert_eq!(got, Some(192), "a job near its ceiling, memory free, was given nothing");
        assert_eq!(job.hold().max_mb(), 192);
        held(192);
    }
    if cfg!(windows) {
        assert_eq!(job.hold().hit_ceiling(), Some(true), "a refusal forgotten with the ceiling it hit");
    }
    act(b"sss"); // 160 MB held: more than it was started with.
    // A request of the SAME priority waits for a neighbour's room (1 GB, almost unused): what is left is promised to it.
    let mut neighbour = admit::run(&req("neighbour", 1_000, false), me, |c| {
        child("hold")(c);
        c.stdin(Stdio::piped());
    })
    .expect("admitted");
    let mut asker = Command::new(me);
    child(&format!("ask:{}", admit::memory_left_mb().unwrap() - 500))(&mut asker);
    let mut asker = asker.spawn().unwrap();
    let claimed = || std::fs::read_dir(ledger).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "want"));
    loop {
        let wake = admit::LedgerWake::new();
        if claimed() {
            break;
        }
        wake.wait(&[asker.id()], std::time::Duration::from_secs(1));
    }
    assert_eq!(job.hold().grow(None), None, "it took the room a waiting request was promised");
    let _ = (asker.kill(), asker.wait());
    drop(neighbour.child().stdin.take());
    let _ = neighbour.wait();
    drop(act);
    drop(to);
    assert!(job.wait().unwrap().success());
}
