//! Why a job did not start, in words.

use crate::Refusal;
use std::fmt;

/// Why a job did not start.
#[derive(Debug)]
pub enum Error {
    /// The machine file is malformed (its path and the line).
    Settings(String),
    /// The addition does not hold, and nothing running could free room by ending (or `wait` was false).
    Refused(Refusal),
    /// The OS refused something (lock, ledger, spawn, job object), named.
    Os(String),
    /// The cores asked can never be given here (the minimum is above every usable core), or `wait` was false while
    /// jobs at least as important held them: every number said (DESIGN.md section 10).
    Cores(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Settings(e) => write!(f, "admit: machine file: {e}"),
            Error::Refused(r) => write!(f, "admit: REFUSED: {r}"),
            Error::Os(e) => write!(f, "admit: {e}"),
            Error::Cores(e) => write!(f, "admit: REFUSED: {e}"),
        }
    }
}

impl std::error::Error for Error {}
