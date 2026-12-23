// The sentinel as its own program, built WITHOUT a console on Windows: started by the logon task, it must never
// open a window on the user's desktop (a console window would also let a click on its X kill the sentinel).
// ⚠️ DO NOT drop `windows_subsystem`: a console program started by the Task Scheduler in the user's session
// always gets a visible console. Its stderr goes nowhere on Windows (std treats a missing handle as a sink);
// `admit sentinel --plan` from a terminal is how a human reads what it decides. Other systems ignore the
// attribute: there the service manager owns stdio.
#![windows_subsystem = "windows"]

// Only its mark is used here: `admit status` reads it from this program's file.
#[allow(dead_code)]
mod mark;
mod sentinel;

use std::process::ExitCode;

fn main() -> ExitCode {
    mark::carry();
    let args: Vec<String> = std::env::args().skip(1).collect();
    sentinel::main(&args)
}
