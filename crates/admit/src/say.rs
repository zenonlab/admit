//! What a program of the door SAYS: a line that nobody reads any more is lost, never a panic.
//!
//! ⚠️ NEVER `println!` or `eprintln!` in these programs: they panic once the reader is gone (`| head`, a terminal
//! closed, a caller ended). Paid on 2027-01-01: the thread that watched a killed command panicked while saying so, its
//! end was never told, and `admit run` waited for it for an hour and a half. The test below refuses both.

use std::fmt::Arguments;
use std::io::Write;

/// One line on stderr: `admit::err(format_args!("..."))`.
pub fn err(line: Arguments<'_>) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

/// One line on stdout.
pub fn out(line: Arguments<'_>) {
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn sources(folder: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(folder).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    #[test]
    fn no_program_of_the_door_prints_with_a_macro_that_panics() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut all = Vec::new();
        for c in std::fs::read_dir(crates).unwrap().flatten() {
            sources(&c.path().join("src"), &mut all);
        }
        assert!(all.len() > 10, "the sources were not found: nothing was judged");
        let macros = [concat!("print", "ln!("), concat!("print", "!(")];
        for p in all {
            for (n, line) in std::fs::read_to_string(&p).unwrap().lines().enumerate() {
                let code = line.trim_start();
                let says = !code.starts_with("//") && macros.iter().any(|m| code.contains(m));
                assert!(!says, "{}:{}: say it with admit::err or admit::out", p.display(), n + 1);
            }
        }
    }
}
