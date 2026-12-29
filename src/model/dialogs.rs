//! Single-line prompt and confirmation dialog state.

use rune::TextEdit;

use super::hosts::{HostId, TabId};

/// Action performed when the user confirms a single-line prompt dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptAction {
    NewFolder { parent_id: Option<HostId> },
    RenameFolder { folder_id: HostId },
    RenameTab { tab_id: TabId },
    NewSftpDir { tab_id: TabId },
    RenameSftpEntry { tab_id: TabId, from: String },
    MoveSftpEntry { tab_id: TabId, from: String },
    ChmodSftpEntry { tab_id: TabId, from: String },
}

/// Lightweight single-line modal prompt (folder/tab/SFTP name input).
pub struct PromptDialog {
    pub title: String,
    pub placeholder: String,
    pub edit: TextEdit,
    pub action: PromptAction,
    pub error: Option<String>,
}

/// Action performed when the user accepts a confirmation dialog.
#[derive(Clone, Debug)]
pub enum ConfirmAction {
    DeleteSftp {
        tab_id: TabId,
        items: Vec<(String, bool)>,
    },
    OverwriteDownloads {
        tab_id: TabId,
        items: Vec<(String, std::path::PathBuf)>,
    },
    OverwriteUpload {
        tab_id: TabId,
        local: std::path::PathBuf,
        name: String,
        remote: String,
    },
    TrustHostKey {
        tab_id: TabId,
        host: String,
        port: u16,
        algorithm: String,
        base64_key: String,
    },
    PasteText {
        tab_id: TabId,
        text: String,
    },
}

/// Small modal confirmation dialog (destructive SFTP actions / overwrite prompts).
pub struct ConfirmDialog {
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub action: ConfirmAction,
}
