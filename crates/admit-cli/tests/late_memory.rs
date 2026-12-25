//! Memory that comes back late, alone in this binary: it moves the machine's « memory left », and the tests of `cli.rs`
//! read it at the same time (2026-12-25: beside them, three turned red).
#![cfg(not(target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ROLE: &str = "ADMIT_CLI_ROLE";

/// The commands of the test are this binary, run as `role`.
#[test]
fn role() {
    match std::env::var(ROLE).as_deref() {
        Ok("exit:0") => std::process::exit(0),
        // `hold:<MB>:<file>`: takes that much memory, writes the file, keeps it a minute.
        Ok(r) if r.starts_with("hold:") => {
            let (mb, mark) = r[5..].split_once(':').unwrap();
            let v = vec![1u8; mb.parse::<usize>().unwrap() << 20];
            std::fs::write(mark, "").unwrap();
            std::thread::sleep(std::time::Duration::from_secs(60));
            std::process::exit(i32::from(v[v.len() / 2] != 1));
        }
        _ => {}
    }
}

fn admit(base: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_admit"));
    c.env("ADMIT_MACHINE_CONF", base.join("machine.conf")).env("ADMIT_LEDGER", base.join("ledger")).env_remove("ADMIT_CORES");
    c
}

fn me() -> PathBuf {
    std::env::current_exe().unwrap()
}

fn role_args<'a>(me: &'a Path) -> [&'a str; 5] {
    [me.to_str().unwrap(), "--exact", "role", "--quiet", "--nocapture"]
}

/// 2026-12-25: memory that comes back while a job of the door still RUNS, with no end and no ledger change to say so
/// (what a job gave back reaches « memory left » seconds after its end). The request read the machine once, then slept
/// to the end of its idle window: a VM waited 60 s for room that was free after a few. It starts at the next reading.
/// macOS compresses the pages this test takes: nothing to measure there.
#[test]
fn memory_that_comes_back_without_a_word_is_seen_while_a_job_runs() {
    let base = std::env::temp_dir().join(format!("admit-back-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    if admit::memory_left_mb().is_none_or(|l| l < 2500) {
        eprintln!("NOT MEASURED: less than 2500 MB left on this machine");
        return;
    }
    let me = me();
    let appears = |p: &Path| (0..500).any(|_| p.exists() || { std::thread::sleep(std::time::Duration::from_millis(20)); false });
    // Outside the door: 1000 MB. In the door: a job holding 400 MB, so its end COULD make the room (not backfill).
    let (out_mark, in_mark) = (base.join("out"), base.join("in"));
    std::fs::write(base.join("machine.conf"), "floor-mb 0\n").unwrap();
    let mut outside = Command::new(&me).args(&role_args(&me)[1..]).env(ROLE, format!("hold:1000:{}", out_mark.display())).spawn().unwrap();
    let mut inside = admit(&base).args(["run", "--name", "holder", "--max", "500", "--"]).args(role_args(&me)).env(ROLE, format!("hold:400:{}", in_mark.display())).spawn().unwrap();
    assert!(appears(&out_mark) && appears(&in_mark), "the two holders did not start");
    // 250 MB short now; once the outside program is gone, room to spare even where no kernel ceiling says what the
    // holder took (an account without scopes): its whole 500 MB are then still counted (CI Linux, 2026-12-25: 500 MB
    // given back were eaten by that count, the wait was right and the test wrong).
    let floor = admit::memory_left_mb().unwrap() + 250;
    std::fs::write(base.join("machine.conf"), format!("floor-mb {floor}\n")).unwrap();
    let mut w = admit(&base).args(["run", "--name", "waits", "--max", "64", "--"]).args(role_args(&me)).env(ROLE, "exit:0").stderr(Stdio::piped()).spawn().unwrap();
    let claimed = || std::fs::read_dir(base.join("ledger")).is_ok_and(|d| d.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".want")));
    let waited = (0..250).any(|_| claimed() || { std::thread::sleep(std::time::Duration::from_millis(20)); false });
    let _ = outside.kill();
    let _ = outside.wait();
    let gone = std::time::Instant::now();
    let limit = admit::OUTSIDE_RECHECK * 5;
    while w.try_wait().unwrap().is_none() && gone.elapsed() < limit {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let ended = w.try_wait().unwrap();
    let left = admit::memory_left_mb();
    let still = inside.try_wait().unwrap().is_none();
    for c in [&mut w, &mut inside] {
        let _ = c.kill();
        let _ = c.wait();
    }
    let mut said = String::new();
    let _ = std::io::Read::read_to_string(&mut w.stderr.take().unwrap(), &mut said);
    assert!(waited, "the request never waited: nothing proven");
    assert!(still, "the holder ended: its end woke the request, nothing proven");
    assert_eq!(ended.and_then(|s| s.code()), Some(0), "still waiting {limit:?} after the memory came back: {left:?} MB left, floor {floor}; the request said: {said}");
    let _ = std::fs::remove_dir_all(&base);
}
