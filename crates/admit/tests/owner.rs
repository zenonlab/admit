//! A job never outlives its owner, the same on the three systems (2027-01-01: an image program lived on with 19 GB after
//! the `admit run` that had started it was killed). The owner is any program that calls `admit::run`: here, this test.
//! The job and what it starts hold one pipe: it closes only once every one of them is gone, and the kernel says it.
#![cfg(unix)]
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const ROLE: &str = "ADMIT_OWNER_ROLE";
/// DECLARED time, for a red only: a job still alive says nothing.
const LIVES_ON: Duration = Duration::from_secs(10);

/// 🛑 The job's grandchild ends by itself long after `LIVES_ON` only: one that read a pipe of its owner ended with the
/// owner whatever the door did, and this test saw nothing (2027-01-01). With a real scope asked for, it also leaves the
/// job's process group: only the scope still holds it.
fn job() -> String {
    let leaves = if std::env::var_os("ADMIT_REQUIRE_CEILING").is_some() { "setsid " } else { "" };
    format!("trap '' TERM; {leaves}sleep 60 & echo ready; wait")
}

fn start() -> admit::Job {
    let sh = job();
    admit::run(&admit::Request { name: "owned", max_mb: 64, ..Default::default() }, "sh", |c| {
        c.args(["-c", &sh]).stdin(Stdio::null()).stdout(Stdio::piped());
    })
    .expect("admitted")
}

/// Waits for the job to be up, lets `end` end its owner, and answers whether everything it had started is gone.
fn all_gone(out: impl Read + Send + 'static, end: impl FnOnce()) -> bool {
    let mut out = BufReader::new(out);
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    end();
    let (said, closed) = mpsc::channel();
    std::thread::spawn(move || said.send(out.read_to_string(&mut line)));
    closed.recv_timeout(LIVES_ON).is_ok()
}

fn folder(tag: &str) -> std::path::PathBuf {
    let own = format!("{}/owner-{tag}-{}", env!("CARGO_TARGET_TMPDIR"), std::process::id());
    std::fs::create_dir_all(&own).and_then(|()| std::fs::write(format!("{own}/machine.conf"), "floor-mb 0\n")).unwrap();
    own.into()
}

/// This binary as the owner: `drop` lets its hold go, `hang` keeps it until killed.
#[test]
fn role() {
    let Ok(role) = std::env::var(ROLE) else { return };
    let (mut child, hold) = start().into_parts();
    let gone = all_gone(child.stdout.take().unwrap(), || if role == "drop" { drop(hold) } else { park(hold) });
    std::process::exit(if gone { 0 } else { 3 });
}

/// The owner up, its job running: said on stdout, then nothing until it is killed.
fn park(_hold: admit::Hold) {
    println!("OWNER UP");
    loop {
        std::thread::park();
    }
}

fn owner(base: &std::path::Path, role: &str) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "role", "--nocapture", "--test-threads=1"]).env(ROLE, role);
    c.env("ADMIT_MACHINE_CONF", base.join("machine.conf")).env("ADMIT_LEDGER", base.join("ledger")).env_remove("ADMIT_CORES");
    c
}

/// The owner survives (exit 0): its keeper never ends the group its owner lives in.
/// Sabotage: `self.kernel.end()` removed from `Hold`'s drop AND the pipe leaked; or the `setpgid` of `keep` removed.
#[test]
fn a_dropped_hold_ends_the_job_and_all_it_started_never_its_owner() {
    let base = folder("drop");
    let ended = owner(&base, "drop").stdout(Stdio::null()).status().unwrap();
    assert_eq!(ended.code(), Some(0), "3: what the job had started lived on; none: the owner itself was ended");
    let _ = std::fs::remove_dir_all(&base);
}

/// `kill -9`, the one end no program can answer, after the signal a closing session sends to everyone in it, keeper
/// included (the job here ignores it: only its keeper can end it). The job is seen gone by the ledger: its life lock is the kernel's.
/// Sabotage: the keeper's shell not started; or its `trap` removed.
#[test]
fn a_killed_owner_leaves_no_job_behind() {
    let base = folder("kill");
    let mut o = owner(&base, "hang").stdout(Stdio::piped()).spawn().unwrap();
    let up = BufReader::new(o.stdout.take().unwrap()).lines().map_while(Result::ok).any(|l| l.ends_with("OWNER UP"));
    assert!(up, "the owner never started its job");
    let entry = std::fs::read_dir(base.join("ledger")).unwrap().flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(|c: char| c.is_ascii_digit())));
    let entry = entry.expect("the job is in the ledger");
    let group = entry.file_name().and_then(|n| n.to_str()?.split('-').next()).expect("the job's first process leads its group").to_owned();
    let entry = std::fs::File::open(entry).unwrap();
    assert!(Command::new("kill").args(["-TERM", "--", &format!("-{group}")]).status().unwrap().success());
    o.kill().unwrap();
    o.wait().unwrap();
    // Every process of the job holds this lock: the kernel gives it once the last one is gone.
    let (said, free) = mpsc::channel();
    std::thread::spawn(move || said.send(entry.lock_shared()));
    assert!(free.recv_timeout(LIVES_ON).is_ok(), "the job outlived its killed owner: memory nobody answers for");
    let _ = std::fs::remove_dir_all(&base);
}
