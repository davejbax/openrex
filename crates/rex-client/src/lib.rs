//! A client for the Rex terminal multiplexer.
//!
//! Rex runs terminals on a server and lets clients show and control them.
//! A client talks to the server over two kinds of WebSocket:
//!
//! - one **control connection** (`/api/control`, subprotocol
//!   `rex.control.v1`) carrying JSON method calls, responses, and events
//!   ([`ControlClient`]);
//! - one **data connection** per visible terminal (`/api/data`, subprotocol
//!   `rex.data.terminal.v1`), a binary handshake followed by the terminal's
//!   byte stream: a Ghostty snapshot, then program output interleaved with
//!   Rex's own APC messages ([`DataStream`], [`terminal_stream`]).
//!
//! Each WebSocket runs over its own byte stream from a [`Connector`]: a Unix
//! socket, a Windows named pipe, or an `ssh -W` forward to a remote server.
//!
//! The server documents the protocol itself at `GET /llms.txt`.

pub mod control;
pub mod data;
pub mod endpoint;
pub mod terminal_stream;
pub mod types;
mod ws;

pub use control::{ClientInfo, ControlClient, ControlEvent, SplitDirection};
pub use data::{DataEnd, DataStream, DataWelcome, TERMINAL_SUBPROTOCOL};
pub use endpoint::{Connector, DEFAULT_TCP_PORT, Endpoint, SshOptions, Tls};
pub use types::*;

/// The control API revision this client is written for.
pub const API_REVISION: u32 = 31;

/// Errors from talking to a Rex server.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Connect(#[from] endpoint::ConnectError),
    #[error("websocket: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("{0}")]
    Api(#[from] ApiError),
    #[error("connection closed: {0}")]
    Closed(String),
    #[error("data connection refused: {reason} (0x{code:02x})")]
    DataRejected { code: u8, reason: &'static str },
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// The API error code, if this is an API error.
    pub fn api_code(&self) -> Option<&str> {
        match self {
            Error::Api(e) => Some(&e.code),
            _ => None,
        }
    }
}
