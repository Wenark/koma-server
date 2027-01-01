mod browser;
mod cdp;
mod config;
mod events;
mod guard;
mod interactive;
mod session;

pub use crate::wasm_v4::Session as WasmSession;
pub use config::WebViewConfig;
pub use interactive::{InteractiveEvent, InteractiveEvents, InteractiveSession};
pub use session::CdpWebView;

#[derive(Debug, thiserror::Error)]
pub enum WebViewError {
    #[error("WebView is disabled (enable server.kcefEnabled)")]
    Disabled,
    #[error("WebView worker failed: {0}")]
    Worker(#[source] tokio::task::JoinError),
    #[error("No Chromium browser found. Set KOMA_WEBVIEW_BROWSER_PATH or KOMA_WEBVIEW_CDP_URL")]
    NoBrowser,
    #[error("WebView blocked navigation to {0}")]
    Blocked(String),
    #[error("WebView disconnected")]
    Disconnected,
    #[error("WebView timed out during {0}")]
    Timeout(&'static str),
    #[error("WebView: {0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Url(#[from] url::ParseError),
    #[error(transparent)]
    Regex(#[from] regex::Error),
    #[error(transparent)]
    Source(#[from] crate::SourceError),
}

impl<T> From<tokio::sync::mpsc::error::SendError<T>> for WebViewError {
    fn from(_: tokio::sync::mpsc::error::SendError<T>) -> Self {
        Self::Disconnected
    }
}

impl From<tokio::sync::AcquireError> for WebViewError {
    fn from(_: tokio::sync::AcquireError) -> Self {
        Self::Disconnected
    }
}

impl From<tokio::sync::oneshot::error::RecvError> for WebViewError {
    fn from(_: tokio::sync::oneshot::error::RecvError) -> Self {
        Self::Disconnected
    }
}

impl From<tokio::sync::watch::error::RecvError> for WebViewError {
    fn from(_: tokio::sync::watch::error::RecvError) -> Self {
        Self::Disconnected
    }
}

impl From<WebViewError> for crate::SourceError {
    fn from(error: WebViewError) -> Self {
        Self::Other(error.to_string())
    }
}

type Result<T> = std::result::Result<T, WebViewError>;

fn string(value: &serde_json::Value, key: &str) -> Result<String> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| WebViewError::Protocol(format!("Missing {key}")))
}

#[cfg(test)]
mod tests;
