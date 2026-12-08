//! `admit`: the memory door for programs that are not Rust (shell, PowerShell, a VM launcher). The SAME door
//! as the library: same ledger, same lock, same addition, same kernel ceiling, same relay.
//!
//!   admit run [--name N] --max MB [--min MB] [--beside MB] [--priority P] [--yields] [--no-wait]
//!             [--no-window] [--wsl-unit <distro>/<unit>] -- <program> [args...]
//!   admit status
//!
//! `run` waits for room (unless --no-wait), runs the command under its ceiling and exits with its code.
//! `--yields`: when a more important job asks for the room, the command is stopped and started again once the
//! door lets it back (the restart is admit's, the caller sees one run). Exit 4 = refused by the door (named on
//! stderr), 2 = bad usage.
//! ⚠️ NEVER a second way of deciding: everything goes through `admit::run`; this file only parses and relays.

use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

const REFUSED: u8 = 4;
const USAGE: u8 = 2;
/// How often a yielding command's owner (this program) looks whether it is asked to give way: the same
/// watch turn as forge's. The only timer here (asked vs not asked is not a kernel event).
const WATCH_EVERY: Duration = Duration::from_secs(1);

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
    program: String,
    rest: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args { name: String::new(), max_mb: 0, min_mb: None, beside_mb: 0, priority: 0, yields: false, wait: true, no_window: false, wsl_unit: None, program: String::new(), rest: Vec::new() };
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
            "--no-wait" => a.wait = false,
            "--no-window" => a.no_window = true,
            "--wsl-unit" => {
                a.wsl_unit = Some(args.get(i + 1).ok_or("--wsl-unit needs <distro>/<unit>")?.clone());
                i += 1;
            }
            o => return Err(format!("unknown option {o}")),
        }
        i += 1;
    }
    a.max_mb = max.ok_or("--max is required")?;
    if a.program.is_empty() {
        return Err("no command: admit run --max <MB> -- <program> [args...]".into());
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
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).status();
    }
    #[cfg(windows)]
    let _ = pid;
}

fn run(a: &Args) -> ExitCode {
    let req = admit::Request {
        name: &a.name,
        max_mb: a.max_mb,
        min_mb: a.min_mb,
        wait: a.wait,
        beside_mb: a.beside_mb,
        priority: a.priority,
        yields: a.yields,
        windows_creation_flags: if a.no_window { 0x0800_0000 } else { 0 },
        wsl_unit: a.wsl_unit.as_deref(),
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
        if !a.yields {
            let code = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
            drop(hold);
            return ExitCode::from(u8::try_from(code).unwrap_or(1));
        }
        // The kernel says when the command ends (a waiting thread); the main thread looks for an ask each turn.
        let pid = child.id();
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let code = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
            let _ = tx.send(code);
            child
        });
        loop {
            match rx.recv_timeout(WATCH_EVERY) {
                Ok(code) => {
                    drop(hold);
                    let _ = waiter.join();
                    return ExitCode::from(u8::try_from(code).unwrap_or(1));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return ExitCode::from(1),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if let Some(who) = hold.asked_to_yield() {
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
    ExitCode::SUCCESS
}

/// `admit jobs [--below P]`: one line per running job, `<pid>\t<priority>\t<yields y|n>\t<age s|->\t<name>`
/// (a stable form other tools read), only those of priority below P when asked. Exit 0 always.
fn jobs(args: &[String]) -> ExitCode {
    let below = match args {
        [] => u8::MAX,
        [flag, p] if flag == "--below" => match p.parse::<u8>() {
            Ok(p) => p,
            Err(_) => return bad_jobs(),
        },
        _ => return bad_jobs(),
    };
    for j in admit::running().into_iter().filter(|j| j.priority < below) {
        let age = j.age_s.map_or("-".to_string(), |a| a.to_string());
        println!("{}\t{}\t{}\t{age}\t{}", j.pid, j.priority, if j.yields { 'y' } else { 'n' }, j.name);
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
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
        Some("jobs") => jobs(&args[1..]),
        _ => {
            eprintln!("usage: admit run [--name N] --max MB [--min MB] [--beside MB] [--priority P] [--yields] [--no-wait] [--no-window] [--wsl-unit <distro>/<unit>] -- <program> [args...]\n       admit status");
            ExitCode::from(USAGE)
        }
    }
}

fn bad_jobs() -> ExitCode {
    eprintln!("usage: admit jobs [--below P]");
    ExitCode::from(USAGE)
}
