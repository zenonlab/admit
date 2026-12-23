//! `admit`: the memory door for programs that are not Rust (shell, PowerShell, a VM launcher). The SAME door
//! as the library: same ledger, same lock, same addition, same kernel ceiling, same relay.
//!
//!   admit run [--name N] (--max MB | --learn [--max CAP] [--again-at-ceiling]) [--min MB] [--beside MB]
//!             [--priority P] [--yields] [--no-wait] [--no-window] [--wsl-unit <distro>/<unit>] [--cores N|MIN-MAX [--cores-var NAME]...]
//!             -- <program> [args...]
//!             [--stops-when-idle] [--needs NAME]...
//!   admit hold --name N --mb MB [--priority P] [--stops-when-idle] -- <release command> [args...]
//!   admit status
//!
//! `--stops-when-idle` (DESIGN.md section 12): measured idle, the command is stopped when any request waits for its
//! room (exit 5, « stopped while idle »): its owner starts it again the day it needs it. `--needs NAME`: the ledger
//! job NAME (a VM, a lease) is never stopped for this one. `hold`: a LEASE of memory held outside any process (a
//! disk image in a RAM disk): counted as held while `admit hold` lives; asked to give way, it runs the release
//! command (its own, given here: never a command read from the shared ledger), then ends.
//! `run` waits for room (unless --no-wait), runs the command under its ceiling and exits with its code.
//! `--learn` (any program, any project): NO size written by a human. The ceiling comes from the peak the kernel
//! measured on the job's last runs, kept under its `--name` (`admit::read_learned`); first run = the machine's
//! `learn-first-mb`; `--max` is then only a cap. `--again-at-ceiling` (idempotent jobs only: a render, a build):
//! a run that failed AT its ceiling starts again with more, at most `AGAIN_MAX` times.
//! `--yields`: when a more important job asks for the room, the command is stopped and started again once the
//! door lets it back (the restart is admit's, the caller sees one run). `--cores`: the cores the command keeps busy
//! (DESIGN.md section 10); it reads what it got in `ADMIT_CORES` and in every `--cores-var` it names
//! (its own job-count variable: `CARGO_BUILD_JOBS`, `OMP_NUM_THREADS`). Exit 4 = refused by the door (named on
//! stderr), 2 = bad usage.
//! ⚠️ NEVER a second way of deciding: everything goes through `admit::run`; this file only parses and relays.

mod mark;
mod sentinel;

use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

const REFUSED: u8 = 4;
/// Stopped because idle and its room was asked for (`--stops-when-idle`): not a failure of the command.
const IDLE_STOPPED: u8 = 5;
const USAGE: u8 = 2;
/// The safety net of a yielding command's owner (this program): it is WOKEN by the kernel when asked to give way
/// (`admit::LedgerWake`); this turn only reads a learned peak and covers a watch the system refused.
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// Restarts of a learned job that failed AT its ceiling (each one asks half again): 2 GB grows past 10 GB in 4.
const AGAIN_MAX: u32 = 4;

struct Args {
    name: String,
    max_mb: u64,
    min_mb: Option<u64>,
    beside_mb: u64,
    priority: u8,
    yields: bool,
    wait: bool,
    no_window: bool,
    wsl_unit: Option<String>,
    cores: Option<(u32, u32)>,
    cores_vars: Vec<String>,
    learn: bool,
    again: bool,
    idle_stop: bool,
    needs: Vec<String>,
    program: String,
    rest: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args { name: String::new(), max_mb: 0, min_mb: None, beside_mb: 0, priority: 0, yields: false, wait: true, no_window: false, wsl_unit: None, cores: None, cores_vars: Vec::new(), learn: false, again: false, idle_stop: false, needs: Vec::new(), program: String::new(), rest: Vec::new() };
    let mut max = None;
    let mut i = 0;
    let num = |v: Option<&String>, k: &str| -> Result<u64, String> { v.ok_or(format!("{k} needs a number"))?.parse().map_err(|_| format!("{k} needs a number of MB")) };
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                let cmd = &args[i + 1..];
                let (p, r) = cmd.split_first().ok_or("nothing to run after --")?;
                a.program = p.clone();
                a.rest = r.to_vec();
                break;
            }
            "--name" => {
                a.name = args.get(i + 1).ok_or("--name needs a value")?.clone();
                i += 1;
            }
            "--max" => {
                max = Some(num(args.get(i + 1), "--max")?);
                i += 1;
            }
            "--min" => {
                a.min_mb = Some(num(args.get(i + 1), "--min")?);
                i += 1;
            }
            "--beside" => {
                a.beside_mb = num(args.get(i + 1), "--beside")?;
                i += 1;
            }
            "--priority" => {
                a.priority = args.get(i + 1).and_then(|v| v.parse().ok()).ok_or("--priority needs 0 to 255")?;
                i += 1;
            }
            "--yields" => a.yields = true,
            "--stops-when-idle" => a.idle_stop = true,
            "--needs" => {
                a.needs.push(args.get(i + 1).ok_or("--needs needs the name of a ledger job")?.clone());
                i += 1;
            }
            "--no-wait" => a.wait = false,
            "--no-window" => a.no_window = true,
            "--learn" => a.learn = true,
            "--again-at-ceiling" => a.again = true,
            "--cores" => {
                a.cores = Some(args.get(i + 1).and_then(|v| admit::decide::cores::parse_cores(v)).ok_or("--cores needs N or MIN-MAX (1 or more)")?);
                i += 1;
            }
            "--cores-var" => {
                a.cores_vars.push(args.get(i + 1).ok_or("--cores-var needs a variable name")?.clone());
                i += 1;
            }
            "--wsl-unit" => {
                a.wsl_unit = Some(args.get(i + 1).ok_or("--wsl-unit needs <distro>/<unit>")?.clone());
                i += 1;
            }
            o => return Err(format!("unknown option {o}")),
        }
        i += 1;
    }
    if a.program.is_empty() {
        return Err("no command: admit run --max <MB> -- <program> [args...]".into());
    }
    if a.learn {
        // The name IS the key of the learned peak: never guessed from the program (two jobs of one program, a
        // render and a probe, need different room).
        if !admit::decide::learned_name_ok(&a.name) {
            return Err("--learn needs --name <letters, digits, ._-> (the key its measured peak is kept under)".into());
        }
        // A WSL job's memory lives in its scope, out of the job object's peak: nothing true to learn from here.
        if a.wsl_unit.is_some() {
            return Err("--learn cannot measure a WSL job (its memory lives in the scope): give --max".into());
        }
        a.max_mb = max.unwrap_or(0); // 0 = no cap
    } else {
        if a.again {
            return Err("--again-at-ceiling needs --learn (a fixed --max would fail the same way again)".into());
        }
        a.max_mb = max.ok_or("--max is required (or --learn --name N: the size is measured, never written)")?;
    }
    if a.name.is_empty() {
        a.name = a.program.clone();
    }
    Ok(a)
}

/// Unix: SIGKILL to the command's process group (it leads its own group, set at start): a command that ignored
/// SIGTERM would hold the room forever. Windows: nothing here, the caller drops the hold, which closes the job
/// and ends the whole tree (KILL_ON_JOB_CLOSE).
fn stop_tree(pid: u32) {
    admit::end_group(pid);
}

/// One look at a learned job: its biggest peak so far, and whether it ever hit its ceiling.
fn look(h: &admit::Hold, peak: &mut Option<u64>, hit: &mut bool) {
    if let Some(p) = h.peak_mb() {
        *peak = Some(peak.map_or(p, |q| q.max(p)));
    }
    *hit |= h.hit_ceiling() == Some(true);
}

fn run(a: &Args) -> ExitCode {
    let first_mb = if a.learn {
        match admit::settings() {
            Ok(s) => s.learn_first_mb,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(REFUSED);
            }
        }
    } else {
        0
    };
    let mut known = if a.learn { admit::read_learned(&a.name) } else { None };
    let mut again = 0;
    'start: loop {
    let cap = (a.max_mb > 0).then_some(a.max_mb);
    let base = if a.learn { admit::decide::learned_ceiling(known, first_mb, cap) } else { a.max_mb };
    let mut curve = if a.learn { admit::read_curve(&a.name) } else { admit::decide::plan::Curve::default() };
    // Memory that buys speed is taken, up to 4 times its need (or the cap) and what is free beyond the floor.
    let max_mb = if a.learn {
        let s = admit::settings().unwrap_or_default();
        let min_gain = admit::machine_memory()
            .map(|(ram, _, _)| admit::decide::plan::detect_profile(ram, admit::has_battery(), admit::has_desktop()))
            .and_then(|d| s.policy(d).ok())
            .map_or(1.0, |p| p.min_gain_s_per_gb);
        let room = admit::memory_left_mb().unwrap_or(0).saturating_sub(s.floor_mb);
        admit::decide::plan::sized_for_speed(base, cap.unwrap_or(base.saturating_mul(4)), room, &curve, a.priority, min_gain)
    } else {
        a.max_mb
    };
    let started = std::time::Instant::now();
    if a.learn {
        match known {
            Some(k) => eprintln!("admit: {}: ceiling {max_mb} MB (learned peak {k} MB)", a.name),
            None => eprintln!("admit: {}: ceiling {max_mb} MB (first run, learn-first-mb)", a.name),
        }
    }
    let cores_vars: Vec<&str> = a.cores_vars.iter().map(String::as_str).collect();
    let needs: Vec<&str> = a.needs.iter().map(String::as_str).collect();
    let req = admit::Request {
        name: &a.name,
        max_mb,
        min_mb: a.min_mb,
        wait: a.wait,
        beside_mb: a.beside_mb,
        priority: a.priority,
        yields: a.yields,
        windows_creation_flags: if a.no_window { 0x0800_0000 } else { 0 },
        wsl_unit: a.wsl_unit.as_deref(),
        cores: a.cores,
        cores_vars: &cores_vars,
        idle_stop: a.idle_stop,
        needs: &needs,
        lease: false,
    };
    loop {
        let job = admit::run(&req, &a.program, |c| {
            c.args(&a.rest);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                c.process_group(0);
            }
        });
        let (mut child, hold) = match job {
            Ok(j) => j.into_parts(),
            Err(admit::Error::Refused(r)) => {
                eprintln!("admit: REFUSED by the memory door: {r}");
                return ExitCode::from(REFUSED);
            }
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(REFUSED);
            }
        };
        // 🛑 EVERY job is watched (2026-12-20): any job may be asked to give way (idle, held past hold-limit-s),
        // its consent never asked. ⚠️ NEVER bring back a « plain job: just wait » branch.
        // Learned: the kernel's peak is read at every watch turn (Linux knows it only while the scope lives) and
        // once more at the end (Windows keeps it after the exit).
        let mut peak: Option<u64> = None;
        let mut hit = false;
        // The kernel says when the command ends (a waiting thread); the main thread looks for an ask each turn.
        let pid = child.id();
        let (tx, rx) = mpsc::channel();
        // The ask to give way is a ledger write: a watching thread wakes this loop at once (`None`), never a
        // fixed look (2026-12-20: a bench copy of rank 2 waited 568 ms behind a once-a-second look).
        let wake = tx.clone();
        std::thread::spawn(move || loop {
            admit::LedgerWake::new().wait(&[], WATCH_EVERY);
            if wake.send(None).is_err() {
                break;
            }
        });
        let name = a.name.clone();
        let waiter = std::thread::spawn(move || {
            let (code, said) = child.wait().map_or((1, None), |s| {
                #[cfg(unix)]
                let signal = std::os::unix::process::ExitStatusExt::signal(&s);
                #[cfg(not(unix))]
                let signal = None;
                admit::decide::ended(&name, s.code(), signal)
            });
            if let Some(said) = said {
                eprintln!("{said}");
            }
            let _ = tx.send(Some(code));
            child
        });
        loop {
            match rx.recv_timeout(WATCH_EVERY) {
                Ok(Some(code)) => {
                    if a.learn {
                        look(&hold, &mut peak, &mut hit);
                    }
                    let max_mb = hold.max_mb();
                    drop(hold);
                    let _ = waiter.join();
                    if a.learn {
                        if code == 0 && !hit {
                            curve.learn(max_mb, started.elapsed().as_secs_f64());
                            let _ = admit::write_curve(&a.name, &curve);
                        }
                        let learned = admit::decide::learned_after(known, peak, hit, max_mb);
                        if learned != known {
                            if let Some(l) = learned {
                                if let Err(e) = admit::write_learned(&a.name, l) {
                                    eprintln!("admit: {}: measured {l} MB, not kept: {e}", a.name);
                                }
                            }
                        }
                        // Failed AT its ceiling: more room, again (only when asked: the job must be idempotent).
                        let grown = admit::decide::learned_ceiling(learned, first_mb, cap);
                        if code != 0 && hit && a.again && again < AGAIN_MAX && grown > max_mb {
                            again += 1;
                            eprintln!("admit: {} failed AT its {max_mb} MB ceiling: started again with {grown} MB ({again}/{AGAIN_MAX})", a.name);
                            known = learned;
                            continue 'start;
                        }
                        if code != 0 && hit {
                            eprintln!("admit: {} failed AT its {max_mb} MB ceiling: the next run asks {grown} MB", a.name);
                        }
                    }
                    return ExitCode::from(u8::try_from(code).unwrap_or(1));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return ExitCode::from(1),
                Ok(None) | Err(mpsc::RecvTimeoutError::Timeout) => {
                    if a.learn {
                        look(&hold, &mut peak, &mut hit);
                        // Its size was measured, never declared: near its ceiling it takes the room nobody holds.
                        if let Some(mb) = hold.grow(cap) {
                            eprintln!("admit: {}: ceiling raised to {mb} MB while it runs (free memory)", a.name);
                        }
                    }
                }
            }
            if let Some(who) = hold.asked_to_yield() {
                if !admit::decide::restarts_when_asked(a.yields, a.idle_stop) {
                    // Its owner starts it again when needed: admit never restarts a stopped job on its own.
                    eprintln!("admit: STOPPED: {who} waits for the memory {} held (idle, or held past hold-limit-s); start it again when needed", a.name);
                    stop_tree(pid);
                    drop(hold);
                    let _ = waiter.join();
                    return ExitCode::from(IDLE_STOPPED);
                }
                eprintln!("admit: GAVE WAY: {who} matters more and waits for the memory {} holds; it starts again once there is room", a.name);
                stop_tree(pid);
                // Windows: closing the job ends the whole tree (KILL_ON_JOB_CLOSE); the waiter then returns.
                drop(hold);
                let _ = waiter.join();
                break;
            }
        }
    }
    }
}

fn status() -> ExitCode {
    let s = match admit::settings() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(USAGE);
        }
    };
    let left = admit::memory_left_mb().map_or("unreadable".into(), |m| format!("{m} MB"));
    println!("memory left {left}, floor {} MB (machine file {})", s.floor_mb, admit::settings_path().display());
    for h in admit::holders(&s) {
        println!("  {} ceiling {} MB, may still take {} MB", h.name, h.max_mb, h.may_grow_mb());
    }
    let cores = admit::machine_cores();
    let usable = cores.map_or("unreadable".into(), |c| admit::decide::cores::usable_cores(c, s.reserve_cores).to_string());
    println!("cores: {usable} usable of {} (reserve-cores {})", cores.map_or("?".into(), |c| c.to_string()), s.reserve_cores);
    for j in admit::running() {
        let c = j.cores.map_or("undeclared (counted as none)".to_string(), |c| c.to_string());
        println!("  {} (pid {}, priority {}) cores {c}", j.name, j.pid, j.priority);
    }
    for old in mark::older_running() {
        println!("{old}");
    }
    ExitCode::SUCCESS
}

/// `admit jobs [--below P]`: one line per running job, `<pid>\t<priority>\t<yields y|n>\t<age s|->\t<name>`
/// (a stable form other tools read), only those of priority below P when asked. Exit 0 always. A lease is no job
/// (`admit::decide::listed_as_work`): `admit status` shows it.
fn jobs(args: &[String]) -> ExitCode {
    let below = match args {
        [] => u8::MAX,
        [flag, p] if flag == "--below" => match p.parse::<u8>() {
            Ok(p) => p,
            Err(_) => return bad_jobs(),
        },
        _ => return bad_jobs(),
    };
    for j in admit::running().into_iter().filter(|j| admit::decide::listed_as_work(j.priority, below, j.lease)) {
        let age = j.age_s.map_or("-".to_string(), |a| a.to_string());
        println!("{}\t{}\t{}\t{age}\t{}", j.pid, j.priority, if j.yields { 'y' } else { 'n' }, j.name);
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    mark::carry();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("run") => match parse(&args[1..]) {
            Ok(a) => run(&a),
            Err(e) => {
                eprintln!("admit: {e}");
                ExitCode::from(USAGE)
            }
        },
        Some("status") => status(),
        Some("hold") => hold(&args[1..]),
        // The lease keeper: a process for the ledger entry to belong to, doing nothing (`hold` starts it).
        Some("keep-lease") => keep_lease(),
        Some("sentinel") => sentinel::main(&args[1..]),
        Some("jobs") => jobs(&args[1..]),
        _ => {
            eprintln!("usage: admit run [--name N] (--max MB | --learn [--max CAP] [--again-at-ceiling]) [--min MB] [--beside MB] [--priority P] [--yields] [--no-wait] [--no-window] [--wsl-unit <distro>/<unit>] [--cores N|MIN-MAX [--cores-var NAME]...] -- <program> [args...] [--stops-when-idle] [--needs NAME]...\n       admit hold --name N --mb MB [--priority P] [--stops-when-idle] -- <release command> [args...]\n       admit status\n       admit jobs [--below P]\n       admit sentinel [--plan]");
            ExitCode::from(USAGE)
        }
    }
}

/// `admit hold`: registers a lease (`Request::lease`) kept by a child that does nothing, and waits. Asked to give way
/// (a more important request, or idle with `--stops-when-idle`), it runs ITS release command, then ends the lease.
/// 🛑 The release runs WHILE the lease is held (its memory is held until released). It fails: said, the lease STAYS
/// registered and the ask is declined (2026-12-17: a lease that ended on a failed release left 5.5 GB uncounted);
/// another request may ask again.
fn hold(args: &[String]) -> ExitCode {
    let a = match parse_hold(args) {
        Ok(a) => a,
        Err(why) => return usage_hold(&why),
    };
    let Ok(me) = admit::own_exe() else { return usage_hold("cannot find admit itself") };
    let req = lease_request(&a);
    let HoldArgs { name, mb, release, .. } = &a;
    let (mut child, hold) = match admit::run(&req, &me, |c| {
        c.arg("keep-lease");
        c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
    }) {
        Ok(j) => j.into_parts(),
        Err(e) => {
            eprintln!("admit: lease {name} not registered: {e}");
            return ExitCode::from(REFUSED);
        }
    };
    eprintln!("admit: lease {name} holds {mb} MB");
    loop {
        // Set BEFORE the look: an ask written in between still wakes the wait below.
        let wake = admit::LedgerWake::new();
        if let Ok(Some(_)) = child.try_wait() {
            eprintln!("admit: lease {name}: its keeper ended, lease gone");
            return ExitCode::from(1);
        }
        if let Some(who) = hold.asked_to_yield() {
            eprintln!("admit: lease {name}: {who} needs its {mb} MB, releasing");
            let code = std::process::Command::new(&release[0]).args(&release[1..]).status().map(|s| s.code().unwrap_or(1)).unwrap_or(127);
            if code != 0 {
                eprintln!("admit: lease {name}: release command ended {code}: the lease stays held");
                hold.decline_ask();
                continue;
            }
            stop_tree(child.id());
            drop(hold);
            let _ = child.kill();
            let _ = child.wait();
            return ExitCode::SUCCESS;
        }
        // Woken by the kernel: its keeper ending, or the ledger changing (an ask is a ledger write).
        wake.wait(&[child.id()], WATCH_EVERY);
    }
}

struct HoldArgs {
    name: String,
    mb: u64,
    priority: u8,
    idle_stop: bool,
    release: Vec<String>,
}

fn parse_hold(args: &[String]) -> Result<HoldArgs, String> {
    let (mut name, mut mb, mut priority, mut idle_stop) = (None, None, 0u8, false);
    let mut i = 0;
    let release: Vec<String> = loop {
        match args.get(i).map(String::as_str) {
            Some("--") => break args[i + 1..].to_vec(),
            Some("--name") => {
                name = args.get(i + 1).cloned();
                i += 1;
            }
            Some("--mb") => {
                mb = args.get(i + 1).and_then(|v| v.parse::<u64>().ok());
                i += 1;
            }
            Some("--priority") => {
                priority = args.get(i + 1).and_then(|v| v.parse().ok()).ok_or("--priority needs 0 to 255")?;
                i += 1;
            }
            Some("--stops-when-idle") => idle_stop = true,
            Some(o) => return Err(format!("unknown option {o}")),
            None => break Vec::new(),
        }
        i += 1;
    };
    let (Some(name), Some(mb)) = (name, mb) else { return Err("--name and --mb are required".into()) };
    if release.is_empty() {
        return Err("no release command after --".into());
    }
    Ok(HoldArgs { name, mb, priority, idle_stop, release })
}

/// A lease always yields (a waiting request asks its release) and asks no room (its memory is already out of
/// « memory left »).
fn lease_request(a: &HoldArgs) -> admit::Request<'_> {
    admit::Request { name: &a.name, max_mb: a.mb, priority: a.priority, yields: true, idle_stop: a.idle_stop, lease: true, ..Default::default() }
}

/// The keeper does nothing but read its standard input, the pipe its `admit hold` keeps open: the kernel closes that
/// pipe when the holder ends, whatever ended it, and the lease goes with it. No clock, the same on the three systems.
/// 🛑 Never left to the job object alone: another program may hold a copy of the job (the sentinel keeps one alive), and
/// on 2026-12-23 a replaced lease of 3.8 GB was still in the ledger four hours after its holder had gone.
fn keep_lease() -> ExitCode {
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    ExitCode::SUCCESS
}

fn usage_hold(why: &str) -> ExitCode {
    eprintln!("admit hold: {why}\nusage: admit hold --name N --mb MB [--priority P] [--stops-when-idle] -- <release command> [args...]");
    ExitCode::from(USAGE)
}

fn bad_jobs() -> ExitCode {
    eprintln!("usage: admit jobs [--below P]");
    ExitCode::from(USAGE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// DESIGN.md section 12: the CLI hands the idle stop and every need to the door; without them a VM between
    /// benches is never stopped, and a job its chain needs is released under it.
    #[test]
    fn idle_stop_and_needs_reach_the_request() {
        let a = parse(&args(&["--max", "64", "--stops-when-idle", "--needs", "fake PC disk", "--needs", "vm", "--", "prog"])).unwrap();
        assert!(a.idle_stop, "--stops-when-idle lost");
        assert_eq!(a.needs, vec!["fake PC disk".to_string(), "vm".to_string()]);
        let b = parse(&args(&["--max", "64", "--", "prog"])).unwrap();
        assert!(!b.idle_stop && b.needs.is_empty(), "idle stop and needs are opt-in");
        assert!(parse(&args(&["--max", "64", "--needs"])).is_err(), "--needs without a name");
    }

    /// A lease stops when idle only if asked (a disk image its owner cannot rebuild must never go by itself).
    #[test]
    fn a_lease_takes_its_options_and_refuses_what_is_missing() {
        let a = parse_hold(&args(&["--name", "disk", "--mb", "5508", "--priority", "1", "--stops-when-idle", "--", "rel", "-x"])).unwrap();
        assert!(a.name == "disk" && a.mb == 5508 && a.priority == 1 && a.idle_stop && a.release == args(&["rel", "-x"]));
        let b = parse_hold(&args(&["--name", "disk", "--mb", "5", "--", "rel"])).unwrap();
        assert!(!b.idle_stop && b.priority == 0, "idle stop is opt-in");
        assert!(parse_hold(&args(&["--name", "disk", "--", "rel"])).is_err(), "--mb required");
        assert!(parse_hold(&args(&["--name", "disk", "--mb", "5"])).is_err(), "a release command required");
        assert!(parse_hold(&args(&["--name", "d", "--mb", "5", "--priority", "x", "--", "r"])).is_err());
        assert!(parse_hold(&args(&["--bogus"])).is_err());
        let r = lease_request(&a);
        assert!(r.yields && r.lease && r.idle_stop && r.max_mb == 5508 && r.priority == 1 && r.name == "disk", "a lease yields, by its own name");
    }
}
