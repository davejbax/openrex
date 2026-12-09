//! WebSocket handshakes over an arbitrary byte stream.

use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::Error;
use crate::endpoint::BoxedStream;

/// Perform a WebSocket handshake at `path` asking for `subprotocol`.
///
/// `authority` is the host (and port) to name in the request; over Unix
/// sockets, named pipes, and SSH forwards any name works.
pub async fn open_websocket(
    stream: BoxedStream,
    authority: &str,
    path: &str,
    subprotocol: &str,
) -> Result<WebSocketStream<BoxedStream>, Error> {
    let mut req = format!("ws://{authority}{path}").into_client_request()?;
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        HeaderValue::from_str(subprotocol).expect("valid header"),
    );
    let mut config = WebSocketConfig::default();
    // The server's messages are at most 1 MiB (control) or 64 KiB (data);
    // leave headroom but keep a bound.
    config.max_message_size = Some(16 << 20);
    config.max_frame_size = Some(16 << 20);
    let (ws, resp) = match tokio_tungstenite::client_async_with_config(req, stream, Some(config)).await {
        Ok(r) => r,
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            let body = resp
                .body()
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).trim().to_string())
                .unwrap_or_default();
            let status = resp.status();
            return Err(Error::Protocol(if status.as_u16() == 403 {
                format!(
                    "the server didn't let this client in (403). A Tailscale listener admits \
                     only the users its access rules allow. {body}"
                )
            } else {
                format!("the server answered {status} instead of a WebSocket. {body}")
            }));
        }
        Err(e) => return Err(e.into()),
    };
    let got = resp
        .headers()
        .get("Sec-WebSocket-Protocol")
        .and_then(|v| v.to_str().ok());
    if got != Some(subprotocol) {
        return Err(Error::Protocol(format!(
            "server didn't accept subprotocol {subprotocol} (got {got:?})"
        )));
    }
    Ok(ws)
}
