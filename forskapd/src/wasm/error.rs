use std::{io, str::FromStr};

use forskap_api::admin::PluginErrorCode;
use wasmtime::Trap;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("loading plugin module")]
    Compile(#[source] wasmtime::Error),
    #[error("{0}")]
    Link(#[source] wasmtime::Error),

    #[error("missing WASI _start() entry point")]
    MissingEntryPoint,
    #[error("missing exported Wasm memory")]
    MissingMemory,
    #[error("invalid provider origin")]
    Origin(#[source] <reqwest::Url as FromStr>::Err),
    #[error("invalid provider origin")]
    InvalidOrigin,

    #[error("{0}")]
    InvalidRequest(&'static str),
    #[error("invalid provider URL")]
    RequestUrl(#[source] <reqwest::Url as FromStr>::Err),
    #[error("invalid HTTP request: {0}")]
    RequestJson(#[source] serde_json::Error),
    #[error(transparent)]
    RequestMethod(#[from] http::method::InvalidMethod),
    #[error(transparent)]
    RequestHeader(#[from] http::header::InvalidHeaderName),
    #[error(transparent)]
    RequestBody(#[from] base64::DecodeError),
    #[error(transparent)]
    ResponseHeader(#[from] http::header::ToStrError),
    #[error("plugin HTTP access denied")]
    HttpAccessDenied,
    #[error("provider requested an unauthorized origin")]
    UnauthorizedOrigin,
    #[error("provider timed out")]
    TimedOut(#[from] tokio::time::error::Elapsed),
    #[error("{0}")]
    LimitExceeded(&'static str),
    #[error("{label}: {source}")]
    Encode {
        label: &'static str,
        source: serde_json::Error,
    },

    #[error("invalid provider output")]
    Decode(#[source] serde_json::Error),
    #[error("provider returned no result")]
    NoResult,
    #[error("plugin result must be an object")]
    InvalidResult,
    #[error("empty plugin error")]
    EmptyGuestMessage,
    #[error("plugin handler failed")]
    Provider,
    #[error("plugin execution failed")]
    Execution(#[source] wasmtime::Error),

    #[error("unsupported plugin operation")]
    UnsupportedOperation,
    #[error("plugin input must be an object")]
    InvalidInput,
    #[error("plugin output still in use")]
    OutputInUse,
    #[error("plugin HTTP request failed")]
    Client(#[from] reqwest::Error),
    #[error("{0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("{0}")]
    Setup(#[source] wasmtime::Error),
}

impl Error {
    pub(super) fn execution(error: wasmtime::Error) -> Self {
        // Wasmtime wraps errors raised by host imports with a Wasm backtrace.
        error.downcast::<Self>().unwrap_or_else(Self::Execution)
    }

    pub(crate) fn code(&self) -> PluginErrorCode {
        use PluginErrorCode as Code;
        match self {
            Self::MissingMemory | Self::MissingEntryPoint | Self::Compile(_) | Self::Link(_) => {
                Code::invalid_artifact
            }
            Self::Origin(_) | Self::InvalidOrigin => Code::invalid_manifest,
            Self::HttpAccessDenied | Self::UnauthorizedOrigin => Code::permission_denied,
            Self::TimedOut(_) => Code::timed_out,
            Self::LimitExceeded(_) => Code::limit_exceeded,
            Self::Encode { source, .. }
                if source.io_error_kind() == Some(io::ErrorKind::FileTooLarge) =>
            {
                Code::limit_exceeded
            }
            Self::Execution(error)
                if matches!(
                    error.downcast_ref::<Trap>(),
                    Some(Trap::OutOfFuel | Trap::StackOverflow | Trap::AllocationTooLarge)
                ) =>
            {
                Code::limit_exceeded
            }
            Self::InvalidRequest(_)
            | Self::RequestUrl(_)
            | Self::RequestJson(_)
            | Self::RequestMethod(_)
            | Self::RequestHeader(_)
            | Self::RequestBody(_)
            | Self::Decode(_)
            | Self::NoResult
            | Self::InvalidResult
            | Self::EmptyGuestMessage => Code::invalid_output,
            Self::ResponseHeader(_) | Self::Provider | Self::Execution(_) => Code::execution_failed,
            Self::UnsupportedOperation
            | Self::InvalidInput
            | Self::OutputInUse
            | Self::Encode { .. }
            | Self::Client(_)
            | Self::Join(_)
            | Self::Setup(_) => Code::internal,
        }
    }
}
