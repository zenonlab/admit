//! Pages of a mapped file are RESERVED beside the ceiling, and the scope's limit leaves room for them (2027-01-01: a 17 GB
//! model read from its file inside a 9 GB ceiling gave no answer in 222 s; then, left out of the addition, it started on
//! a machine without room for it).
//! Alone in its program: it names its own ledger.
#![cfg(target_os = "linux")]
use std::process::Stdio;

#[test]
fn a_job_reads_its_file_beside_its_ceiling_and_the_door_reserves_both() {
    let own = format!(
        "{}/file-pages-{}",
        env!("CARGO_TARGET_TMPDIR"),
        std::process::id()
    );
    std::fs::create_dir_all(&own)
        .and_then(|()| std::fs::write(format!("{own}/machine.conf"), "floor-mb 0\n"))
        .unwrap();
    // SAFETY: the only test of this program, before anything starts.
    unsafe {
        std::env::set_var("ADMIT_LEDGER", format!("{own}/ledger"));
        std::env::set_var("ADMIT_MACHINE_CONF", format!("{own}/machine.conf"));
    }
    // A file bigger than the memory left: refused, its program never started.
    let left = admit::memory_left_mb().expect("memory left");
    let started = std::path::Path::new(&own).join("started");
    let too_big = admit::Request {
        name: "file without room",
        max_mb: 64,
        file_mb: left,
        wait: false,
        ..Default::default()
    };
    match admit::run(&too_big, "touch", |c| {
        c.arg(&started);
    }) {
        Err(admit::Error::Refused(_)) => {}
        Err(e) => panic!("another refusal: {e}"),
        Ok(mut job) => {
            let _ = job.wait();
            panic!("started, though its file has no room");
        }
    }
    assert!(!started.exists());
    let says = "cut -d: -f3 /proc/self/cgroup; cat /sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/memory.max; read wait";
    let asked = admit::Request {
        name: "reader",
        max_mb: 64,
        file_mb: 32,
        ..Default::default()
    };
    let job = admit::run(&asked, "sh", |c| {
        c.args(["-c", says])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
    });
    let (child, hold) = job.expect("admitted").into_parts();
    assert_eq!(hold.max_mb(), 64, "the pages are not part of its ceiling");
    // While it runs, the next request counts its file too.
    let held = admit::holders(&admit::settings().unwrap());
    let reader = held.iter().find(|h| h.name.starts_with("reader"));
    assert_eq!(reader.expect("in the ledger").max_mb, 96);
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    let mut lines = said.lines();
    if lines.next().is_some_and(|l| l.contains("/admit-")) {
        assert_eq!(
            lines.next(),
            Some((96 << 20).to_string().as_str()),
            "{said}"
        );
    } else {
        assert!(
            std::env::var_os("ADMIT_REQUIRE_CEILING").is_none(),
            "no scope, though one is required: {said}"
        );
    }
}
