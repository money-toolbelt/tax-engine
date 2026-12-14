//! The engine's error type. Its variants keep the exit-code contract the
//! predecessor CLI shared with its family (usage 2, not found 4, upstream 5,
//! anything else 1), so the collector can map an engine error onto the same
//! exit code and an error DTO reads the same in the browser and on the Mac.

use std::fmt;

/// An error from reading or computing over the data root. Callers outside
/// the crate match with a wildcard arm, so a variant can be added later.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CliError {
    /// Bad input: a malformed file, a figure out of range, an unknown year.
    /// Exit 2.
    Usage(String),
    /// Nothing to compute from: a missing scenario, a year with no
    /// parameters. Exit 4.
    NotFound(String),
    /// The data root's own reader failed (a listing or a download that did
    /// not answer). Exit 5.
    Upstream(String),
    /// Anything else. Exit 1.
    Other(String),
}

impl CliError {
    /// The exit code the collector maps this error onto.
    pub fn exit_code(&self) -> i32 {
        match self {
            CliError::Usage(_) => 2,
            CliError::NotFound(_) => 4,
            CliError::Upstream(_) => 5,
            CliError::Other(_) => 1,
        }
    }

    /// The machine-readable slug for an error DTO.
    pub fn code(&self) -> &'static str {
        match self {
            CliError::Usage(_) => "usage",
            CliError::NotFound(_) => "not_found",
            CliError::Upstream(_) => "upstream",
            CliError::Other(_) => "error",
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::Usage(m) | CliError::Other(m) => write!(f, "{m}"),
            CliError::NotFound(m) => write!(f, "not found: {m}"),
            CliError::Upstream(m) => write!(f, "network/upstream error: {m}"),
        }
    }
}

impl std::error::Error for CliError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_display_match_the_family_contract() {
        assert_eq!(CliError::Usage("x".into()).exit_code(), 2);
        assert_eq!(CliError::NotFound("x".into()).exit_code(), 4);
        assert_eq!(CliError::Upstream("x".into()).exit_code(), 5);
        assert_eq!(CliError::Other("x".into()).exit_code(), 1);
        assert_eq!(CliError::NotFound("x".into()).to_string(), "not found: x");
        assert_eq!(
            CliError::Upstream("x".into()).to_string(),
            "network/upstream error: x"
        );
    }
}
