//! Data connections: one WebSocket at `/api/data` per stream, such as a
//! terminal's output. Binary handshake, then a byte stream from the server.

use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::Error;
use crate::endpoint::{BoxedStream, Connector};
use crate::ws::open_websocket;

pub const TERMINAL_SUBPROTOCOL: &str = "rex.data.terminal.v1";

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

const MSG_HELLO: u8 = 0x01;
const MSG_RESUME: u8 = 0x02;
const MSG_WELCOME: u8 = 0x81;
const MSG_REJECT: u8 = 0x82;

/// The server's answer to a HELLO or RESUME.
#[derive(Clone, Copy)]
pub struct DataWelcome {
    pub reconnect_token: [u8; 16],
    /// How long the server keeps the stream for a resume, in milliseconds.
    pub resume_window_ms: u32,
    /// Marks Rex's own messages in a terminal stream.
    pub nonce: u64,
}

impl std::fmt::Debug for DataWelcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataWelcome")
            .field("resume_window_ms", &self.resume_window_ms)
            .field("nonce", &self.nonce)
            .finish_non_exhaustive()
    }
}

impl DataWelcome {
    pub fn parse(b: &[u8]) -> Result<DataWelcome, Error> {
        if b.len() < 32 || b[0] != MSG_WELCOME {
            return Err(Error::Protocol(format!(
                "malformed data WELCOME ({} bytes)",
                b.len()
            )));
        }
        let mut reconnect_token = [0u8; 16];
        reconnect_token.copy_from_slice(&b[1..17]);
        let resume_window_ms = u32::from_le_bytes(b[20..24].try_into().unwrap());
        let nonce = u64::from_le_bytes(b[24..32].try_into().unwrap());
        Ok(DataWelcome {
            reconnect_token,
            resume_window_ms,
            nonce,
        })
    }
}

/// Why a data stream ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataEnd {
    /// The stream finished normally (status 1000).
    Ended,
    /// The block closed (status 4000). Don't reconnect.
    BlockClosed,
    /// Start over with a new ticket (status 1013).
    ReconnectRequired,
    /// Anything else: the connection dropped or the server stopped the
    /// stream. A resume may work.
    Dropped(String),
}

/// An open data connection.
pub struct DataStream {
    ws: WebSocketStream<BoxedStream>,
    welcome: DataWelcome,
    /// Stream bytes handed to the caller across every connection of this
    /// stream, for RESUME.
    received: u64,
}

/// Human-readable meaning of a REJECT reason.
pub fn reject_reason(code: u8) -> &'static str {
    match code {
        0x01 => "unknown, expired, or used ticket",
        0x02 => "this client already has a connection to that stream",
        0x03 => "stream not available",
        0x04 => "limit reached",
        0x05 => "malformed or late handshake",
        0x06 => "server failure",
        0x07 => "wrong subprotocol",
        _ => "unknown reason",
    }
}

impl DataStream {
    /// Open a stream with a ticket from `data.connect`.
    pub async fn open(connector: &Connector, ticket: &str, subprotocol: &str) -> Result<DataStream, Error> {
        let raw = decode_ticket(ticket)?;
        let mut hello = Vec::with_capacity(17);
        hello.push(MSG_HELLO);
        hello.extend_from_slice(&raw);
        Self::handshake(connector, subprotocol, hello, 0).await
    }

    /// Resume a dropped stream where it left off.
    pub async fn resume(
        connector: &Connector,
        subprotocol: &str,
        token: &[u8; 16],
        received: u64,
    ) -> Result<DataStream, Error> {
        let mut msg = Vec::with_capacity(25);
        msg.push(MSG_RESUME);
        msg.extend_from_slice(token);
        msg.extend_from_slice(&received.to_le_bytes());
        Self::handshake(connector, subprotocol, msg, received).await
    }

    async fn handshake(
        connector: &Connector,
        subprotocol: &str,
        first: Vec<u8>,
        received: u64,
    ) -> Result<DataStream, Error> {
        let stream = connector.connect().await?;
        let mut ws = open_websocket(stream, &connector.http_authority(), "/api/data", subprotocol).await?;
        ws.send(Message::binary(first)).await?;
        let welcome = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            loop {
                match ws.next().await {
                    Some(Ok(Message::Binary(b))) => {
                        if b.first() == Some(&MSG_REJECT) {
                            let code = b.get(1).copied().unwrap_or(0);
                            return Err(Error::DataRejected {
                                code,
                                reason: reject_reason(code),
                            });
                        }
                        return DataWelcome::parse(&b);
                    }
                    Some(Ok(Message::Close(f))) => {
                        return Err(Error::Closed(describe_close(f.as_ref())));
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.into()),
                    None => return Err(Error::Closed("data connection ended during handshake".into())),
                }
            }
        })
        .await
        .map_err(|_| Error::Protocol("timed out waiting for data WELCOME".into()))??;
        Ok(DataStream {
            ws,
            welcome,
            received,
        })
    }

    pub fn welcome(&self) -> &DataWelcome {
        &self.welcome
    }

    pub fn received(&self) -> u64 {
        self.received
    }

    /// The next piece of the stream, or why it ended.
    pub async fn next_chunk(&mut self) -> Result<Vec<u8>, DataEnd> {
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Binary(b))) => {
                    self.received += b.len() as u64;
                    return Ok(b.to_vec());
                }
                Some(Ok(Message::Close(f))) => {
                    return Err(match f.as_ref().map(|f| u16::from(f.code)) {
                        Some(1000) => DataEnd::Ended,
                        Some(4000) => DataEnd::BlockClosed,
                        Some(1013) => DataEnd::ReconnectRequired,
                        _ => DataEnd::Dropped(describe_close(f.as_ref())),
                    });
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(DataEnd::Dropped(e.to_string())),
                None => return Err(DataEnd::Dropped("connection ended".into())),
            }
        }
    }

    /// End the stream for good (status 1000).
    pub async fn close(mut self) {
        let _ = self
            .ws
            .close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: "".into(),
            }))
            .await;
    }
}

fn describe_close(f: Option<&CloseFrame>) -> String {
    match f {
        Some(f) => format!("{} {}", u16::from(f.code), f.reason),
        None => "closed".into(),
    }
}

fn decode_ticket(ticket: &str) -> Result<[u8; 16], Error> {
    let t = ticket.trim_end_matches('=');
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(t)
        .map_err(|e| Error::Protocol(format!("bad ticket: {e}")))?;
    raw.try_into()
        .map_err(|_| Error::Protocol("ticket isn't 16 bytes".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_ticket() {
        assert_eq!(
            decode_ticket("AAECAwQFBgcICQoLDA0ODw").unwrap(),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
        );
        assert!(decode_ticket("AAEC").is_err());
    }

    #[test]
    fn parses_welcome() {
        let mut b = vec![0x81];
        b.extend_from_slice(&[7u8; 16]);
        b.extend_from_slice(&[0, 0, 0]);
        b.extend_from_slice(&60_000u32.to_le_bytes());
        b.extend_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        let w = DataWelcome::parse(&b).unwrap();
        assert_eq!(w.reconnect_token, [7u8; 16]);
        assert_eq!(w.resume_window_ms, 60_000);
        assert_eq!(w.nonce, 0x1122_3344_5566_7788);
        assert!(DataWelcome::parse(&b[..31]).is_err());
    }
}
