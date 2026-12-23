//! Which admit runs where: every program of this build carries its number, and `admit status` names each running admit
//! of an older one. 2026-12-17: a sentinel built before a fix ran on for days beside the new one and removed live
//! entries of the shared ledger; nothing said it was there.

use admit::decide::{BUILD_MARK, build_of, older_build};

/// This build's mark, in the file of EVERY admit program.
static MARK: &str = concat!("admit-build-mark:", env!("ADMIT_BUILD"), ";");

/// Keeps the mark in the file of a program that never reads it: each `main` calls it. 🛑 NEVER `#[used]` instead: it
/// holds the compiler only, the Windows linker dropped the mark (2026-12-23: the sentinel just replaced was named old).
pub fn carry() {
    std::hint::black_box(MARK);
}

/// `admit status`'s last lines: one per running admit older than this program, with what to do about it.
pub fn older_running() -> Vec<String> {
    let mine = build_of(MARK.as_bytes()).unwrap_or(0);
    debug_assert!(MARK.starts_with(BUILD_MARK));
    let mut said = Vec::new();
    for name in ["admit", "admit-sentinel"] {
        for (pid, file) in admit::programs_named(name) {
            let Some(file) = file.filter(|f| std::fs::File::open(f).is_ok()) else {
                said.push(format!("{name} (pid {pid}): its build cannot be read from this account"));
                continue;
            };
            let theirs = admit::build_of(&file);
            if older_build(theirs, mine) {
                said.push(format!("{name} (pid {pid}) runs an OLDER build than this one ({}, {}): it reads the same ledger by older rules until it ends", theirs.map_or("no mark".into(), |t| format!("{t} < {mine}")), file.display()));
            }
        }
    }
    said
}
