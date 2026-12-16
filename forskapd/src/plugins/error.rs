//! Plugin failures keep their causes until the admin RPC boundary.
use forskap_api::admin::PluginErrorCode as Code;

use crate::{error::Error as DaemonError, wasm};

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("plugin manager unavailable")]
    Unavailable,
    #[error("unknown plugin {0}")]
    UnknownPlugin(String),
    #[error("plugin disabled")]
    Disabled,
    #[error("unknown plugin command")]
    UnknownCommand,
    #[error("{0}")]
    InvalidArguments(String),
    #[error("invalid plugin option: {0}")]
    InvalidOptions(#[source] serde_json::Error),
    #[error("stale plugin descriptor")]
    StaleDescriptor,
    #[error("installation requires approval of the current preview")]
    ApprovalRequired,
    #[error("encoded module exceeds 64 MiB")]
    ArtifactTooLarge,
    #[error("invalid base64 plugin")]
    Encoding(#[from] base64::DecodeError),
    #[error("{0}")]
    InvalidArtifact(&'static str),
    #[error(transparent)]
    Artifact(#[from] forskap_plugin::Error),
    #[error("{0}")]
    InvalidManifest(String),
    #[error("{0}")]
    InvalidConfiguration(String),
    #[error("plugin requires login")]
    LoginRequired,
    #[error("invalid plugin keyring entry")]
    InvalidKeyringEntry,
    #[error(transparent)]
    Keychain(#[from] DaemonError),
    #[error("different account active")]
    AccountMismatch,
    #[error("plugin identity changed")]
    IdentityChanged,
    #[error("credential permission denied")]
    CredentialDenied,
    #[error("network permission denied")]
    NetworkDenied,
    #[error("incomplete coverage for {0}, use --refresh")]
    MissingCoverage(String),
    #[error("incomplete coverage for {resource}: {detail} (retry at {retry_at})")]
    SyncFailed {
        resource: String,
        detail: String,
        retry_at: u64,
    },
    #[error("{0}")]
    Superseded(&'static str),
    #[error("{0}")]
    InvalidOutput(String),
    #[error(transparent)]
    Runtime(#[from] wasm::Error),
    #[error("{0}")]
    Action(String),
    #[error("plugin cache: {0}")]
    Cache(String),
    #[error("plugin storage: {0}")]
    Storage(#[from] fjall::Error),
    #[error("invalid plugin storage key: {0}")]
    Key(#[from] std::str::Utf8Error),
    #[error("plugin JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid plugin timestamp: {0}")]
    Timestamp(#[from] std::num::TryFromIntError),
    #[error("generating plugin installation ID: {0}")]
    InstallationId(#[from] getrandom::Error),
}

impl Error {
    pub(crate) fn code(&self) -> Code {
        match self {
            Self::UnknownPlugin(_) => Code::unknown_plugin,
            Self::Disabled => Code::plugin_disabled,
            Self::UnknownCommand => Code::unknown_command,
            Self::InvalidArguments(_) | Self::InvalidOptions(_) => Code::invalid_arguments,
            Self::StaleDescriptor => Code::stale_descriptor,
            Self::ApprovalRequired => Code::approval_required,
            Self::ArtifactTooLarge => Code::limit_exceeded,
            Self::Encoding(_) | Self::InvalidArtifact(_) => Code::invalid_artifact,
            Self::Artifact(error) => error.code(),
            Self::InvalidManifest(_) => Code::invalid_manifest,
            Self::InvalidConfiguration(_) => Code::invalid_configuration,
            Self::LoginRequired => Code::login_required,
            Self::Keychain(DaemonError::KeychainLocked) => Code::keychain_locked,
            Self::Keychain(_) | Self::InvalidKeyringEntry => Code::keychain_unavailable,
            Self::AccountMismatch | Self::IdentityChanged => Code::account_mismatch,
            Self::CredentialDenied | Self::NetworkDenied => Code::permission_denied,
            Self::MissingCoverage(_) => Code::missing_coverage,
            Self::SyncFailed { .. } => Code::sync_failed,
            Self::Superseded(_) => Code::superseded,
            Self::InvalidOutput(_) => Code::invalid_output,
            Self::Action(_) => Code::execution_failed,
            Self::Runtime(error) => error.code(),
            Self::Unavailable
            | Self::Cache(_)
            | Self::Storage(_)
            | Self::Key(_)
            | Self::Json(_)
            | Self::Timestamp(_)
            | Self::InstallationId(_) => Code::internal,
        }
    }
}
