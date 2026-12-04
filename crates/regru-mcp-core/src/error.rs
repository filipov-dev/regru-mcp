//! Ошибки вызова MCP-инструментов.

use std::fmt;

use regru_api::RegRuError;
use regru_api::spec::AccessLevel;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError(String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

impl From<RegRuError> for ToolError {
    fn from(err: RegRuError) -> Self {
        Self(describe_regru_error_for(&err, AccessLevel::Read))
    }
}

const UNKNOWN_OUTCOME: &str = " The request changes data and its result is unknown: it may \
    have been applied. Do not repeat it before checking the current state, and tell the user.";

pub fn describe_regru_error_for(err: &RegRuError, level: AccessLevel) -> String {
    let changes = level != AccessLevel::Read;
    let hint = match err {
        RegRuError::Network(_) if changes => UNKNOWN_OUTCOME,
        RegRuError::Network(_) => " Retry later; if it repeats, ask the user to check the network.",
        RegRuError::Http { status, .. } => match status {
            400 | 422 => " Check the arguments against the tool schema.",
            404 => " Check the resource IDs and the path.",
            429 => " Rate limited: retry later.",
            500..=599 if changes => UNKNOWN_OUTCOME,
            500..=599 => " REG.RU server error: retry later.",
            _ => "",
        },
        RegRuError::Json(_) => {
            " The response shape is unexpected; do not repeat a request that \
             changes data without checking its result."
        }
        _ => "",
    };
    let mut text = err.to_string();
    if !text.ends_with('.') {
        text.push('.');
    }
    text.push_str(hint);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_mutations_warn_against_blind_retry() {
        let err = RegRuError::Network("timed out".into());
        let write_msg = describe_regru_error_for(&err, AccessLevel::Write);
        assert!(write_msg.contains("result is unknown"), "{write_msg}");
        assert!(
            !write_msg.to_lowercase().contains("retry later"),
            "{write_msg}"
        );

        let read_msg = describe_regru_error_for(&err, AccessLevel::Read);
        assert!(read_msg.contains("Retry later"), "{read_msg}");
    }
}
