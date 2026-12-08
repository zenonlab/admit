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
        Ok("hold") => {
            let mut s = String::new();
            let _ = std::io::stdin().read_to_string(&mut s);
        }
        _ => {}
    }
}

fn child(role: &str) -> impl FnOnce(&mut Command) + use<> {
    let role = role.to_string();
    move |c: &mut Command| {
        c.args(["--exact", "eater", "--test-threads=1", "--quiet"]).env(ROLE, role).stdout(Stdio::null()).stderr(Stdio::null());
    }
}

fn req(name: &str, max_mb: u64, wait: bool) -> admit::Request<'_> {
    admit::Request { name, max_mb, min_mb: None, wait, windows_creation_flags: 0, beside_mb: 0, priority: 0, yields: false, wsl_unit: None }
}

#[test]
fn door() {
    let base = std::env::temp_dir().join(format!("admit-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let conf = base.join("machine.conf");
    std::fs::write(&conf, "floor-mb 0\n").unwrap();
    // SAFETY: set once, before any thread of this test reads them; `eater` never reads them.
    unsafe {
        std::env::set_var("ADMIT_MACHINE_CONF", &conf);
        std::env::set_var("ADMIT_LEDGER", base.join("ledger"));
    }
    let me = std::env::current_exe().unwrap();
    let left = admit::memory_left_mb().expect("memory left readable on every supported OS");
    assert!(left > 2_500, "test needs 2.5 GB free, has {left} MB");

    // 1. Refusal by addition: asking more than the machine has.
    match admit::run(&req("too big", left + 1_000_000, false), &me, child("eat:1")) {
        Err(admit::Error::Refused(r)) => assert!(r.to_string().contains("asked"), "{r}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a job bigger than the machine started"),
    }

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
    assert!(under.wait().unwrap().success(), "a job under its ceiling failed");
    // 5. The peak, as the kernel counts it: Windows keeps it after the exit (Linux only while the job runs),
    //    the REFUSED try included (measured 06/12/2026: eat 300 under 64 => peak 301): peak > ceiling = it hit it.
    if cfg!(windows) {
        let (u, o) = (under.hold().peak_mb().expect("peak of a finished job"), over.hold().peak_mb().expect("peak"));
        assert!((390..=1_200).contains(&u) && o > 64 && under.hold().hit_ceiling() == Some(false) && over.hold().hit_ceiling() == Some(true), "kernel peaks wrong: under {u} MB (ate 400), over {o} MB (ceiling 64: the refused try must show)");
    }

    drop(over);
    drop(under);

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
        // The owner's watch turn (forge looks every second); bounded, a test never hangs.
        let mut who = None;
        for _ in 0..500 {
            who = build.hold().asked_to_yield();
            if who.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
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
    let _ = std::fs::remove_dir_all(&base);
}
