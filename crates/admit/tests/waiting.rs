//! A wait a caller does on its own (outside `run`) is declared in the report its caller named, by admit's ONE
//! writer: `wait` when it opens, `done` when it is dropped, under an id apart from this process's own `run` waits.
//! Its own test binary: the report is named by a process-wide variable no other test may see.

#[test]
fn a_wait_done_outside_run_is_declared_open_then_closed_in_the_named_report() {
    let base = std::env::temp_dir().join(format!("admit-waiting-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let report = base.join("waits");
    // SAFETY of the test: this binary holds this single test, nothing else reads the environment meanwhile.
    unsafe { std::env::set_var(admit::WAIT_REPORT_VAR, &report) };
    let w = admit::waiting("arbiter");
    let open = std::fs::read_to_string(&report).unwrap();
    assert!(open.starts_with("wait ") && open.lines().count() == 1, "{open:?}");
    assert!(open.split(' ').nth(1).is_some_and(|id| id.ends_with("-arbiter")), "{open:?}");
    std::thread::sleep(std::time::Duration::from_millis(30)); // DECLARED time: a wait must last to be measured
    drop(w);
    let both = std::fs::read_to_string(&report).unwrap();
    assert!(both.lines().count() == 2 && both.lines().nth(1).is_some_and(|l| l.starts_with("done ")), "{both:?}");
    let waited = admit::decide::waited_ms(&both, 0);
    assert!(waited >= 30, "the closed wait counts whole: {waited} ms of {both:?}");
    unsafe { std::env::remove_var(admit::WAIT_REPORT_VAR) };
    drop(admit::waiting("none"));
    assert_eq!(std::fs::read_to_string(&report).unwrap(), both, "no report named: nothing written");
    let _ = std::fs::remove_dir_all(&base);
}
