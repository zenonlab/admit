//! What the door asks a WSL distribution: the memory of its units, and a unit's limit raised.

use std::io;
use std::os::windows::process::CommandExt;
use std::process::Command;

/// The memory of systemd units of ONE WSL distribution (`Request::wsl_unit`): each cgroup's `memory.current`, all
/// in ONE `wsl.exe -d <distro> -u root -e head -v -n 1 <file>...` (`admit_decide::wsl_reads` groups them: one start
/// per distribution, never per job, since this runs under the machine lock). Each name is ONE argument, validated by
/// `admit_decide::parse_wsl_unit`; never a shell. Blocks parsed by file name (`parse_head_blocks`): a missing file
/// leaves its unit out (counted whole), never shifts a value. Time declared: wsl.exe answers in about 0.2 s, and a
/// WSL that does not answer is undecidable from here (alive or frozen) ⇒ 5 s, then nothing = all counted whole.
/// Returns head's whole text (memory AND processor files of every unit, one start): the caller parses it.
pub fn wsl_head(distro: &str, files: &[String]) -> String {
    let args: Vec<&str> = ["head", "-v", "-n", "1"].into_iter().chain(files.iter().map(String::as_str)).collect();
    wsl_text(distro, &args)
}

/// Raises the memory limit of a running unit, then READS it back: the kernel's own value is the answer (`None` = it
/// could not be read). `--runtime`: gone with the unit, nothing is written for the next start.
pub fn raise_unit(distro: &str, unit: &str, to_mb: u64) -> Option<bool> {
    let (name, limit) = (admit_decide::guest::unit_name(unit), format!("MemoryMax={to_mb}M"));
    wsl_text(distro, &["systemctl", "set-property", "--runtime", &name, &limit]);
    let files = [admit_decide::wsl_unit_cgroup_file(unit), admit_decide::guest::wsl_unit_max_file(unit)];
    admit_decide::guest::unit_limited_to(unit, &wsl_head(distro, &files), to_mb)
}

/// One program run as root in `distro`, its whole output; nothing when it is not up: a stopped Linux holds no unit, and
/// the question itself would start it (`admit_decide::guest::question`).
fn wsl_text(distro: &str, args: &[&str]) -> String {
    let running = wsl_answer(&["--list", "--running", "--quiet"]);
    let asked = admit_decide::guest::question(&running, distro, args).map(|q| wsl_answer(&q)).unwrap_or_default();
    String::from_utf8_lossy(&asked).into_owned()
}

/// What `wsl.exe <args>` writes; nothing after 5 s (declared above).
fn wsl_answer(args: &[&str]) -> Vec<u8> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(mut child) = Command::new("wsl.exe")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return Vec::new();
    };
    let Some(mut out) = child.stdout.take() else { return Vec::new() };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = io::Read::read_to_end(&mut out, &mut s);
        let _ = tx.send(s);
    });
    let text = match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(t) => t,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Vec::new();
        }
    };
    // A missing file makes head exit non-zero while the others are printed: the blocks decide, not the code.
    let _ = child.wait();
    text
}
