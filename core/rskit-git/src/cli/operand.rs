//! Guard for caller-controlled values passed to git as arguments.

use rskit_errors::AppResult;

use crate::error::GitError;

/// Returns `value` unchanged unless git would read it as an option or it is empty.
///
/// Git parses any argument starting with `-` as an option, so a caller-controlled revision such as `--output=<file>` or remote such as `--upload-pack=<cmd>` must never reach the command line. No valid ref, revision, remote, or config key starts with `-`.
pub(super) fn operand<'a>(kind: &'static str, value: &'a str) -> AppResult<&'a str> {
    if value.is_empty() || value.starts_with('-') {
        return Err(GitError::InvalidOperand {
            kind,
            value: value.to_string(),
        }
        .into());
    }
    Ok(value)
}
