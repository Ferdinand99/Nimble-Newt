//! Platform-independent logic for Nimble Newt: everything that can be tested without a webview.

pub mod catalog;
pub mod diff;
pub mod editorconfig;
pub mod encoding;
pub mod eol;
pub mod extensions;
pub mod fileio;
pub mod folder;
pub mod git;
mod git_guard;
#[cfg(test)]
mod git_testpack;
pub mod hash;
pub mod largeedit;
pub mod largefile;
pub mod mdassets;
pub mod search;
pub mod session;
pub mod spell;
pub mod update;
pub mod userlang;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Msg(String),
    #[error("{0} was changed by another program since it was opened")]
    Conflict(String),
    /// Saving would lose characters the target encoding (the label) cannot represent.
    #[error("some characters cannot be represented in {0}")]
    Lossy(String),
    /// A save needs more room than the drive has free: (bytes needed, bytes free).
    #[error("not enough free space on the drive: saving needs {0} bytes, {1} are free; nothing was written")]
    NoSpace(u64, u64),
    /// An edit of a large file would go past the limits of what is kept in memory (see largeedit.rs).
    #[error("{0}")]
    Limit(String),
    /// An edit of a large file was made for a version of the file that was read again since (follow mode).
    #[error("{0}")]
    Stale(String),
    /// A large file was changed in place by another program: its edits can only be exported now.
    #[error("{0}")]
    Detached(String),
    /// A large file was saved, but could not be read again afterwards; the tab has to open it again.
    #[error("{0}")]
    Reopen(String),
    #[error("invalid pattern: {0}")]
    Pattern(String),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
