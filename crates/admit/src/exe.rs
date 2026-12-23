//! This program's own file, to start it again.

use std::io;
use std::path::{Path, PathBuf};

/// This program's own file. 🛑 NEVER `current_exe()` bare to start oneself again: on Linux, once an install has replaced
/// the running file, the kernel names the old one « <path> (deleted) » (2026-12-23: a queue never started, by that name).
/// The file now at that path is the one to start.
pub fn own_exe() -> io::Result<PathBuf> {
    std::env::current_exe().map(|p| replaced_exe(p, |q| q.is_file()))
}

fn replaced_exe(named: PathBuf, is_file: impl Fn(&Path) -> bool) -> PathBuf {
    let now = named.to_str().and_then(|n| n.strip_suffix(" (deleted)")).map(PathBuf::from);
    now.filter(|p| !is_file(&named) && is_file(p)).unwrap_or(named)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_replaced_while_it_runs_is_found_at_its_path() {
        let at = |named: &str, files: &[&str]| replaced_exe(named.into(), |q| files.iter().any(|f| Path::new(f) == q));
        assert_eq!(at("/b/admit (deleted)", &["/b/admit"]), Path::new("/b/admit"));
        assert_eq!(at("/b/admit", &["/b/admit"]), Path::new("/b/admit"));
        // Really named so, or nothing there now: the kernel's own answer.
        assert_eq!(at("/b/admit (deleted)", &["/b/admit (deleted)", "/b/admit"]), Path::new("/b/admit (deleted)"));
        assert_eq!(at("/b/admit (deleted)", &[]), Path::new("/b/admit (deleted)"));
        assert_eq!(own_exe().unwrap(), std::env::current_exe().unwrap());
    }
}
