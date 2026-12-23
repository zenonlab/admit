//! A supervised program on the real OS (`admit::supervise`), with a stand-in: a COPY of this test binary run as `role`.
//! 🛑 Never the real sentinel here: it would box the session running the tests.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

const DIR: &str = "ADMIT_SUPERVISE_DIR";
const ROLE: &str = "ADMIT_SUPERVISE_ROLE";
/// DECLARED time: how long a step may take before the test calls it stuck (a loaded CI machine).
const MOST: Duration = Duration::from_secs(30);

fn words() -> Vec<String> {
    ["--exact", "role", "--nocapture", "--quiet", "--"].map(String::from).to_vec()
}

fn program(dir: &Path) -> PathBuf {
    dir.join(format!("standin{}", std::env::consts::EXE_SUFFIX))
}

fn starts(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("start-")).count()
}

/// Asks until it is so: the stand-in's files are the only witness, no event names them all.
fn until(what: &str, mut so: impl FnMut() -> bool) {
    let t = Instant::now();
    while !so() {
        assert!(t.elapsed() < MOST, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The stand-in, its supervisor and a job of the door: this binary again, told by its environment and its words.
#[test]
fn role() {
    let Ok(dir) = std::env::var(DIR).map(PathBuf::from) else { return };
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--plan") {
        std::process::exit(0);
    }
    if let Some(i) = args.iter().position(|a| a == "--held-by") {
        admit::hold_while(args[i + 1].parse().unwrap());
        std::fs::write(dir.join(format!("start-{}", std::process::id())), "").unwrap();
        loop {
            if std::fs::remove_file(dir.join("die")).is_ok() {
                std::process::exit(3);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    match std::env::var(ROLE).as_deref() {
        Ok("supervisor") => std::process::exit(i32::from(admit::supervise(&program(&dir), &words(), "--plan"))),
        Ok("job") => {
            let req = admit::Request { name: "supervise test job", max_mb: 64, ..Default::default() };
            let me = std::env::current_exe().unwrap();
            let job = admit::run(&req, &me, |c| {
                c.args(words()).env(ROLE, "work").stdin(Stdio::null());
            });
            let (mut child, hold) = job.unwrap().into_parts();
            let _ = child.wait();
            drop(hold);
            std::process::exit(0);
        }
        Ok("work") => {
            std::fs::write(dir.join("working"), "").unwrap();
            until("the test lets the job end", || dir.join("finish").exists());
            std::process::exit(0);
        }
        _ => {}
    }
}

fn start(dir: &Path, role: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(words())
        .env(DIR, dir)
        .env(ROLE, role)
        .env("ADMIT_LEDGER", dir.join("ledger"))
        .env_remove("ADMIT_CORES")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Puts `bytes` at the stand-in's path the way an install does: the running file set aside, another one in its place.
fn install(dir: &Path, n: u64, bytes: Option<&[u8]>) {
    let new = dir.join("new");
    match bytes {
        Some(b) => std::fs::write(&new, b).unwrap(),
        None => drop(std::fs::copy(std::env::current_exe().unwrap(), &new).unwrap()),
    }
    let later = SystemTime::now() + Duration::from_secs(10 * n);
    std::fs::File::options().write(true).open(&new).unwrap().set_modified(later).unwrap();
    if program(dir).exists() {
        std::fs::rename(program(dir), dir.join(format!("aside-{n}"))).unwrap();
    }
    std::fs::rename(new, program(dir)).unwrap();
}

/// 2026-12-17 and 2026-12-23: a sentinel older than its file ran for days; replaced by hand beside a build, it took every
/// program down. Here: started, kept beside a job, replaced once the job ends, started again when it dies, kept when its
/// new file is broken, gone with its supervisor.
#[test]
fn a_supervised_program_follows_its_file_and_never_beside_a_job() {
    let dir = std::env::temp_dir().join(format!("admit-supervise-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("ledger")).unwrap();
    install(&dir, 0, None);
    let mut sup = start(&dir, "supervisor");
    until("the first start", || starts(&dir) == 1);

    let mut job = start(&dir, "job");
    until("a job of the door", || dir.join("working").exists());
    install(&dir, 1, None);
    // DECLARED time: nothing signals « it did not happen »; long enough for a wrong replacement to be seen.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(starts(&dir), 1, "replaced beside a running job");
    std::fs::write(dir.join("finish"), "").unwrap();
    until("its new file takes over once the job ended", || starts(&dir) == 2);
    assert!(job.wait().unwrap().success());

    std::fs::write(dir.join("die"), "").unwrap();
    until("started again after its death", || starts(&dir) == 3);

    install(&dir, 2, Some(b"not a program"));
    std::thread::sleep(Duration::from_millis(1500));
    std::fs::write(dir.join("die"), "").unwrap();
    until("the running one stayed, alive, beside a broken file", || !dir.join("die").exists());
    assert_eq!(starts(&dir), 3, "a broken file took over");

    // An install moves several files: each wakes the supervisor in front of a file that does not start yet. Counted as
    // deaths, they used up its tries and it left before the good file came (macOS CI, 2026-12-23).
    for i in 0..8 {
        std::fs::write(dir.join(format!("moving-{i}")), "").unwrap();
        std::thread::sleep(Duration::from_millis(100)); // DECLARED time: one wake for each file, never one for all
    }
    assert!(sup.try_wait().unwrap().is_none(), "the supervisor left while files were moving");
    install(&dir, 3, None);
    // At least: a file put down between the look at its date and the start is started, then taken for a new one and
    // started again (macOS CI, 2026-12-23: five starts, the fourth never seen alone). A replacement is never missed.
    until("a good file after a broken one", || starts(&dir) >= 4);
    let mut out = sup.stdout.take().unwrap();
    sup.kill().unwrap();
    sup.wait().unwrap();
    // The stand-in holds the same pipe: its end is the stand-in's own.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(out.read_to_end(&mut Vec::new()).is_ok()));
    assert_eq!(rx.recv_timeout(MOST), Ok(true), "the program outlived its supervisor");
    let _ = std::fs::remove_dir_all(&dir);
}
