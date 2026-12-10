//! Error types for the agentic navigation guide

use crate::path_codec::render_os_component;
use std::path::PathBuf;
use thiserror::Error;

/// Shared result type for binary-internal operations
pub(crate) type Result<T> = std::result::Result<T, AppError>;

/// Top-level application error type
#[derive(Debug, Error)]
pub(crate) enum AppError {
    /// Error was already printed to stderr in a command-specific format
    #[error("{0}")]
    Reported(Box<AppError>),

    /// Syntax error in the navigation guide
    #[error("syntax error: {0}")]
    Syntax(#[from] SyntaxError),

    /// Semantic error when verifying against filesystem
    #[error("semantic error: {0}")]
    Semantic(#[from] SemanticError),

    /// I/O error
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Pattern parsing error
    #[error("invalid glob pattern: {0}")]
    GlobPattern(#[from] globset::Error),

    /// WalkDir error
    #[error("filesystem walk error: {0}")]
    WalkDir(#[from] walkdir::Error),

    /// Unsupported non-UTF-8 filesystem path/name
    #[error(
        "non-UTF-8 filesystem names are not supported: {}",
        render_os_component(.path.as_os_str())
    )]
    NonUtf8Path { path: PathBuf },

    /// Other errors
    #[error("{0}")]
    Other(String),
}

impl AppError {
    /// Mark this error as already reported to stderr.
    pub(crate) fn reported(self) -> Self {
        if matches!(self, Self::Reported(_)) {
            self
        } else {
            Self::Reported(Box::new(self))
        }
    }

    /// Returns true when this error has already been printed to stderr.
    pub(crate) fn is_reported(&self) -> bool {
        matches!(self, Self::Reported(_))
    }

    /// Returns the underlying error with any reporting wrapper removed.
    pub(crate) fn root_cause(&self) -> &Self {
        match self {
            Self::Reported(inner) => inner.root_cause(),
            _ => self,
        }
    }
}

/// Syntax errors in navigation guide format
#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum SyntaxError {
    /// Invalid guide document or missing opening sentinel marker
    #[error(
        "line {line}: invalid guide document or missing opening <agentic-navigation-guide> marker"
    )]
    MissingOpeningMarker { line: usize },

    /// Invalid guide document or missing closing sentinel marker
    #[error(
        "line {line}: invalid guide document or missing closing </agentic-navigation-guide> marker"
    )]
    MissingClosingMarker { line: usize },

    /// Multiple guide blocks found
    #[error("line {line}: multiple <agentic-navigation-guide> blocks found")]
    MultipleGuideBlocks { line: usize },

    /// Empty guide block
    #[error("empty navigation guide block")]
    EmptyGuideBlock,

    /// Invalid list format
    #[error("line {line}: invalid list format - must start with '-'")]
    InvalidListFormat { line: usize },

    /// Invalid special directory
    #[error("line {line}: invalid special directory '{path}' (. and .. are not allowed)")]
    InvalidSpecialDirectory { line: usize, path: String },

    /// Inconsistent indentation
    #[error("line {line}: inconsistent indentation - expected {expected} spaces, found {found}")]
    InconsistentIndentation {
        line: usize,
        expected: usize,
        found: usize,
    },

    /// Invalid indentation level
    #[error(
        "line {line}: invalid hierarchy indentation - use a 1-16 space unit, do not exceed depth 256, and indent only immediately after a directory"
    )]
    InvalidIndentationLevel { line: usize },

    /// Blank line in guide block
    #[error("line {line}: blank lines are not allowed within the guide block")]
    BlankLineInGuide { line: usize },

    /// Invalid path format
    #[error("line {line}: invalid path format '{path}'")]
    InvalidPathFormat { line: usize, path: String },

    /// Invalid wildcard choice syntax
    #[error("line {line}: invalid wildcard choice syntax in '{path}': {message}")]
    InvalidWildcardSyntax {
        line: usize,
        path: String,
        message: String,
    },

    /// An entry listed below a path that the guide lists as a regular file
    #[error(
        "line {line}: entry '{path}' is listed below '{file}', which the guide lists as a regular file"
    )]
    EntryBelowFile {
        line: usize,
        path: String,
        file: String,
    },

    /// Adjacent placeholders
    #[error("line {line}: placeholder entries (...) cannot be adjacent to each other")]
    AdjacentPlaceholders { line: usize },

    /// Placeholder with children
    #[error("line {line}: placeholder entries (...) cannot have child elements")]
    PlaceholderWithChildren { line: usize },
}

/// Semantic errors when verifying against filesystem
#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum SemanticError {
    /// File or directory not found
    #[error("line {line}: {item_type} '{path}' not found at {full_path}")]
    ItemNotFound {
        line: usize,
        item_type: String,
        path: String,
        full_path: String,
    },

    /// Type mismatch (file vs directory)
    #[error("line {line}: expected {expected} but found {found} at '{path}'")]
    TypeMismatch {
        line: usize,
        expected: String,
        found: String,
        path: String,
    },

    /// Permission denied accessing item
    #[error("line {line}: permission denied accessing '{path}'")]
    PermissionDenied { line: usize, path: String },

    /// Placeholder with no unmentioned items
    #[error(
        "line {line}: placeholder (...) must refer to at least one unlisted item in '{parent}'"
    )]
    PlaceholderNoUnmentionedItems { line: usize, parent: String },

    /// Path resolves outside the configured verification root
    #[error("line {line}: '{path}' crosses the configured verification root boundary")]
    PathEscapesRoot {
        line: usize,
        path: String,
        root: PathBuf,
        resolved: PathBuf,
    },

    /// Verification encountered a non-UTF-8 filesystem entry while enumerating directory contents
    #[error("line {line}: non-UTF-8 filesystem names are unsupported while enumerating '{path}'")]
    NonUtf8Path { line: usize, path: PathBuf },
}

impl SyntaxError {
    /// Get the line number associated with this error, if any
    pub(crate) fn line_number(&self) -> Option<usize> {
        match self {
            Self::MissingOpeningMarker { line }
            | Self::MissingClosingMarker { line }
            | Self::MultipleGuideBlocks { line }
            | Self::InvalidListFormat { line }
            | Self::InvalidSpecialDirectory { line, .. }
            | Self::InconsistentIndentation { line, .. }
            | Self::InvalidIndentationLevel { line }
            | Self::BlankLineInGuide { line }
            | Self::InvalidPathFormat { line, .. }
            | Self::InvalidWildcardSyntax { line, .. }
            | Self::EntryBelowFile { line, .. }
            | Self::AdjacentPlaceholders { line }
            | Self::PlaceholderWithChildren { line } => Some(*line),
            Self::EmptyGuideBlock => None,
        }
    }
}

impl SemanticError {
    /// Get the line number associated with this error
    pub(crate) fn line_number(&self) -> usize {
        match self {
            Self::ItemNotFound { line, .. }
            | Self::TypeMismatch { line, .. }
            | Self::PermissionDenied { line, .. }
            | Self::PlaceholderNoUnmentionedItems { line, .. }
            | Self::PathEscapesRoot { line, .. }
            | Self::NonUtf8Path { line, .. } => *line,
        }
    }
}

/// Format errors for display with optional context
pub(crate) struct ErrorFormatter;

impl ErrorFormatter {
    /// Format an error with line context if available
    pub(crate) fn format_with_context(error: &AppError, file_content: Option<&str>) -> String {
        match error.root_cause() {
            AppError::Syntax(e) => {
                if let Some(line_num) = e.line_number() {
                    Self::format_with_line_context(e.to_string(), line_num, file_content)
                } else {
                    e.to_string()
                }
            }
            AppError::Semantic(e) => {
                Self::format_with_line_context(e.to_string(), e.line_number(), file_content)
            }
            _ => error.to_string(),
        }
    }

    fn format_with_line_context(
        error_msg: String,
        line_num: usize,
        file_content: Option<&str>,
    ) -> String {
        if let Some(content) = file_content {
            if let Some(line) = content.lines().nth(line_num.saturating_sub(1)) {
                format!("{}\n    {}", error_msg, line.trim())
            } else {
                error_msg
            }
        } else {
            error_msg
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AppError;

    #[cfg(unix)]
    #[test]
    fn non_utf8_generation_paths_render_every_byte() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let error = AppError::NonUtf8Path {
            path: OsStr::from_bytes(b"root/bad\xFF").into(),
        };
        assert_eq!(
            error.to_string(),
            "non-UTF-8 filesystem names are not supported: \
             \"\\x72\\x6F\\x6F\\x74\\x2F\\x62\\x61\\x64\\xFF\""
        );
    }

    #[cfg(windows)]
    #[test]
    fn ill_formed_generation_paths_render_every_code_unit() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let error = AppError::NonUtf8Path {
            path: OsString::from_wide(&[0x0062, 0xD800]).into(),
        };
        assert_eq!(
            error.to_string(),
            "non-UTF-8 filesystem names are not supported: \"\\u{0062}\\u{D800}\""
        );
    }
}
