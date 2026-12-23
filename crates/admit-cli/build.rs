//! The build's number, the same for every program of one build: the time of the newest source it is made of. Read by
//! `admit status` from the file of each running admit (`src/mark.rs`). Runs again only when a source changes.

use std::path::Path;
use std::time::UNIX_EPOCH;

fn newest(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let of = |p: &Path| if p.is_dir() { newest(p) } else { p.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()) };
    rd.flatten().map(|e| of(&e.path())).max().unwrap_or(0)
}

fn main() {
    let sources = ["src", "../admit/src", "../admit-decide/src"];
    for s in sources {
        println!("cargo::rerun-if-changed={s}");
    }
    println!("cargo::rustc-env=ADMIT_BUILD={}", sources.iter().map(|s| newest(Path::new(s))).max().unwrap_or(0));
}
