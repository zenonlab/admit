//! Pages of a mapped file are never reserved, and the scope's limit leaves room for them (2027-01-01: a 17 GB model read
//! from its file inside a 9 GB ceiling gave no answer in 222 s, with memory free beside it).
//! Alone in its program: it names its own ledger.
#![cfg(target_os = "linux")]
use std::process::Stdio;

#[test]
fn a_job_reads_its_file_beside_its_ceiling_and_reserves_only_its_ceiling() {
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
    let says = "cut -d: -f3 /proc/self/cgroup; cat /sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/memory.max";
    let asked = admit::Request {
        name: "reader",
        max_mb: 64,
        file_mb: 32,
        ..Default::default()
    };
    let job = admit::run(&asked, "sh", |c| {
        c.args(["-c", says])
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
    });
    let (child, hold) = job.expect("admitted").into_parts();
    assert_eq!(hold.max_mb(), 64, "the pages are not part of what it holds");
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
