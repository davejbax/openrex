//! The control connection: one WebSocket at `/api/control` that carries
//! every method call and event, as JSON text messages.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::endpoint::Connector;
use crate::types::*;
use crate::ws::open_websocket;
use crate::{API_REVISION, Error};

pub const CONTROL_SUBPROTOCOL: &str = "rex.control.v1";

/// How long to wait for the server's welcome.
const WELCOME_TIMEOUT: Duration = Duration::from_secs(15);
/// How often to ping the server so a dead connection is noticed.
const PING_INTERVAL: Duration = Duration::from_secs(60);

/// What this client tells the server about itself.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ClientInfo {
    pub kind: String,
    pub platform: String,
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl ClientInfo {
    /// Describe this program as an app on the current platform.
    pub fn app(name: &str, version: &str) -> Self {
        let platform = match std::env::consts::OS {
            "windows" => "windows",
            "macos" => "macos",
            "linux" => "linux",
            "freebsd" => "freebsd",
            _ => "other",
        };
        ClientInfo {
            kind: "app".into(),
            platform: platform.into(),
            name: name.into(),
            version: version.into(),
            label: None,
        }
    }
}

/// Something the server sent without being asked, or the end of the
/// connection.
#[derive(Debug, Clone)]
pub enum ControlEvent {
    /// A server event, with its place in the connection's event order.
    Event { seq: u64, event: ServerEvent },
    /// The connection closed. Pending and later calls fail.
    Closed { reason: String },
}

type Pending = HashMap<String, oneshot::Sender<Result<(u64, Value), Error>>>;

struct Inner {
    out: mpsc::UnboundedSender<Message>,
    pending: Mutex<Pending>,
    next_id: AtomicU64,
    closed: AtomicBool,
    welcome: Welcome,
}

/// A connected control connection. Cheap to clone; every clone shares the
/// same WebSocket.
#[derive(Clone)]
pub struct ControlClient {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ControlClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlClient")
            .field("client_id", &self.inner.welcome.client.as_ref().map(|c| &c.id))
            .finish()
    }
}

impl ControlClient {
    /// Open a control connection, say hello, and wait for the welcome.
    ///
    /// Events arrive on the returned receiver; keep reading it, or the
    /// server will eventually drop the connection for falling behind.
    pub async fn connect(
        connector: &Connector,
        info: &ClientInfo,
        reconnect_token: Option<&str>,
    ) -> Result<(ControlClient, mpsc::UnboundedReceiver<ControlEvent>), Error> {
        let stream = connector.connect().await?;
        let ws = open_websocket(stream, &connector.http_authority(), "/api/control", CONTROL_SUBPROTOCOL).await?;
        let (mut sink, mut source) = ws.split();

        let mut hello = json!({
            "type": "hello",
            "api_revision": API_REVISION,
            "client": info,
        });
        if let Some(tok) = reconnect_token {
            hello["reconnect_token"] = Value::String(tok.to_string());
        }
        sink.send(Message::text(hello.to_string())).await?;

        let welcome: Welcome = tokio::time::timeout(WELCOME_TIMEOUT, async {
            loop {
                match source.next().await {
                    Some(Ok(Message::Text(t))) => {
                        let w: Welcome = serde_json::from_str(&t)?;
                        if w.r#type != "welcome" || w.protocol != CONTROL_SUBPROTOCOL {
                            return Err(Error::Protocol(format!(
                                "expected a welcome, got {}",
                                w.r#type
                            )));
                        }
                        return Ok(w);
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return Err(Error::Closed(
                            frame
                                .map(|f| format!("{} {}", u16::from(f.code), f.reason))
                                .unwrap_or_else(|| "closed before welcome".into()),
                        ));
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.into()),
                    None => return Err(Error::Closed("closed before welcome".into())),
                }
            }
        })
        .await
        .map_err(|_| Error::Protocol("timed out waiting for the server's welcome".into()))??;

        tracing::debug!(
            client_id = ?welcome.client.as_ref().map(|c| &c.id),
            api_revision = welcome.api_revision,
            "control connection open"
        );

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            out: out_tx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            welcome,
        });

        // Writer: forwards queued messages and pings the server.
        tokio::spawn(async move {
            let mut ping = tokio::time::interval(PING_INTERVAL);
            ping.tick().await;
            loop {
                tokio::select! {
                    msg = out_rx.recv() => match msg {
                        Some(m) => {
                            let close = matches!(m, Message::Close(_));
                            if sink.send(m).await.is_err() || close { break; }
                        }
                        None => {
                            let _ = sink.send(Message::Close(None)).await;
                            break;
                        }
                    },
                    _ = ping.tick() => {
                        if sink.send(Message::Ping(Default::default())).await.is_err() { break; }
                    }
                }
            }
        });

        // Reader: routes responses to their callers and events to the app.
        let reader_inner = inner.clone();
        tokio::spawn(async move {
            let reason = loop {
                match source.next().await {
                    Some(Ok(Message::Text(t))) => {
                        if let Err(e) = route_message(&reader_inner, &ev_tx, &t) {
                            tracing::warn!("bad message from server: {e}");
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        break frame
                            .map(|f| format!("{} {}", u16::from(f.code), f.reason))
                            .unwrap_or_else(|| "closed".into());
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break e.to_string(),
                    None => break "connection ended".into(),
                }
            };
            reader_inner.closed.store(true, Ordering::SeqCst);
            let pending: Vec<_> = reader_inner.pending.lock().unwrap().drain().collect();
            for (_, tx) in pending {
                let _ = tx.send(Err(Error::Closed(reason.clone())));
            }
            let _ = ev_tx.send(ControlEvent::Closed { reason });
        });

        Ok((ControlClient { inner }, ev_rx))
    }

    pub fn welcome(&self) -> &Welcome {
        &self.inner.welcome
    }

    pub fn client_id(&self) -> Option<&str> {
        self.inner.welcome.client.as_ref().map(|c| c.id.as_str())
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Close the connection with a close frame, which ends the client at once.
    pub fn close(&self) {
        let _ = self.inner.out.send(Message::Close(None));
    }

    /// Send a request now and return a future for its response.
    ///
    /// The request is queued before this returns, so requests made one after
    /// another from the same thread reach the server in that order even if
    /// their futures are awaited elsewhere, such as in spawned tasks. Use it
    /// for key presses, which must arrive in order but shouldn't wait for
    /// each other's round trips.
    pub fn request(
        &self,
        method: &str,
        payload: Value,
    ) -> impl std::future::Future<Output = Result<(u64, Value), Error>> + Send + 'static {
        let rx = self.enqueue(method, payload);
        async move {
            match rx {
                Err(e) => Err(e),
                Ok(rx) => rx
                    .await
                    .unwrap_or_else(|_| Err(Error::Closed("control connection is closed".into()))),
            }
        }
    }

    fn enqueue(
        &self,
        method: &str,
        payload: Value,
    ) -> Result<oneshot::Receiver<Result<(u64, Value), Error>>, Error> {
        if self.is_closed() {
            return Err(Error::Closed("control connection is closed".into()));
        }
        let id = format!("c{}", self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let mut req = json!({"type": "request", "id": id, "method": method});
        if !payload.is_null() {
            req["payload"] = payload;
        }
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id.clone(), tx);
        if self.inner.out.send(Message::text(req.to_string())).is_err() {
            self.inner.pending.lock().unwrap().remove(&id);
            return Err(Error::Closed("control connection is closed".into()));
        }
        Ok(rx)
    }

    /// Call a method and return the response's `seq` along with its payload.
    pub async fn call_with_seq(&self, method: &str, payload: Value) -> Result<(u64, Value), Error> {
        self.request(method, payload).await
    }

    /// Call a method and return its payload.
    pub async fn call(&self, method: &str, payload: Value) -> Result<Value, Error> {
        Ok(self.call_with_seq(method, payload).await?.1)
    }

    /// Call a method and decode its payload.
    pub async fn call_as<T: DeserializeOwned>(&self, method: &str, payload: Value) -> Result<T, Error> {
        let v = self.call(method, payload).await?;
        Ok(serde_json::from_value(v)?)
    }

    // ---- Convenience wrappers for the methods a terminal client needs. ----

    pub async fn server_status(&self) -> Result<Value, Error> {
        self.call("server.status", Value::Null).await
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionSummary>, Error> {
        let r: SessionList = self.call_as("session.list", Value::Null).await?;
        Ok(r.sessions.unwrap_or_default())
    }

    /// Attach to a session. Returns the response seq and the session's view.
    pub async fn attach(&self, session_id: &str) -> Result<(u64, SessionView), Error> {
        let (seq, v) = self
            .call_with_seq("session.attach", json!({"session_id": session_id}))
            .await?;
        let r: AttachResult = serde_json::from_value(v)?;
        Ok((seq, r.view))
    }

    pub async fn detach(&self, session_id: &str) -> Result<(), Error> {
        self.call("session.detach", json!({"session_id": session_id}))
            .await?;
        Ok(())
    }

    /// Start receiving server-wide events, such as sessions being created.
    pub async fn attach_all(&self) -> Result<Vec<SessionSummary>, Error> {
        let r: SessionList = self
            .call_as("session.attach_all", json!({"event_scope": "session"}))
            .await?;
        Ok(r.sessions.unwrap_or_default())
    }

    pub async fn view(&self, session_id: &str) -> Result<SessionView, Error> {
        self.call_as("session.view", json!({"session_id": session_id}))
            .await
    }

    /// Create a session with one window holding a shell.
    pub async fn create_session(&self, label: Option<&str>) -> Result<CreateSessionResult, Error> {
        let mut p = json!({
            "initial_windows": [
                {"layout": {"block": {"flavor": SHELL_FLAVOR}}}
            ]
        });
        if let Some(l) = label.filter(|l| !l.is_empty()) {
            p["label"] = Value::String(l.to_string());
        }
        self.call_as("session.create", p).await
    }

    /// Open a new window (tab) with a shell.
    pub async fn new_window(&self, session_id: &str) -> Result<NewWindowResult, Error> {
        self.call_as(
            "session.new_window",
            json!({
                "session_id": session_id,
                "layout": {"block": {"flavor": SHELL_FLAVOR}},
            }),
        )
        .await
    }

    /// Split beside a block, starting a new shell.
    pub async fn new_split(
        &self,
        session_id: &str,
        block_id: &str,
        direction: SplitDirection,
    ) -> Result<Value, Error> {
        let dir = match direction {
            SplitDirection::Right => "horizontal",
            SplitDirection::Below => "vertical",
        };
        self.call(
            "session.new_split",
            json!({
                "session_id": session_id,
                "anchor_id": block_id,
                "direction": dir,
                "side": "after",
                "focus": true,
                "layout": {"block": {"flavor": SHELL_FLAVOR}},
            }),
        )
        .await
    }

    pub async fn close_block(&self, session_id: &str, block_id: &str) -> Result<(), Error> {
        self.call(
            "block.close",
            json!({"session_id": session_id, "block_id": block_id, "undoable": true}),
        )
        .await?;
        Ok(())
    }

    pub async fn focus_window(&self, session_id: &str, window_id: &str) -> Result<(), Error> {
        self.call(
            "session.focus_window",
            json!({"session_id": session_id, "window_id": window_id}),
        )
        .await?;
        Ok(())
    }

    pub async fn focus_block(&self, session_id: &str, block_id: &str) -> Result<(), Error> {
        self.call(
            "session.focus_block",
            json!({"session_id": session_id, "block_id": block_id}),
        )
        .await?;
        Ok(())
    }

    /// Get a ticket for a block's terminal data stream.
    pub async fn data_connect_terminal(&self, session_id: &str, block_id: &str) -> Result<DataTicket, Error> {
        self.call_as(
            "data.connect",
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "data_ref_id": "terminal",
                "subprotocol": crate::data::TERMINAL_SUBPROTOCOL,
            }),
        )
        .await
    }

    /// Claim blocks so their terminals follow this client's size.
    pub async fn own_blocks(&self, session_id: &str, block_ids: &[String], take: bool) -> Result<Value, Error> {
        self.call(
            "session.own_block",
            json!({
                "session_id": session_id,
                "block_ids": block_ids,
                "mode": if take { "take" } else { "request" },
            }),
        )
        .await
    }

    pub async fn resize_terminal(
        &self,
        session_id: &str,
        block_id: &str,
        cols: u16,
        rows: u16,
        cell_px: Option<(u16, u16)>,
    ) -> Result<(), Error> {
        let mut args = json!({"columns": cols.max(1), "rows": rows.max(1)});
        if let Some((w, h)) = cell_px {
            args["cell_width_px"] = json!(w.max(1));
            args["cell_height_px"] = json!(h.max(1));
        }
        self.call(
            "com.superlogical.terminal.resize",
            json!({"session_id": session_id, "block_id": block_id, "args": args}),
        )
        .await?;
        Ok(())
    }

    /// Send a key press to a block, letting the server's key bindings and the
    /// terminal's keyboard modes decide what it types. The key is queued
    /// before this returns (see [`request`](Self::request)).
    pub fn send_key(
        &self,
        session_id: &str,
        block_id: &str,
        key: &KeyEvent,
    ) -> impl std::future::Future<Output = Result<(u64, Value), Error>> + Send + 'static {
        self.request(
            "client.key",
            json!({"session_id": session_id, "block_id": block_id, "key": key}),
        )
    }

    /// Paste text into a block (bracketed if the program asked for it).
    /// Queued before this returns, in order with keys.
    pub fn paste(
        &self,
        session_id: &str,
        block_id: &str,
        text: &str,
    ) -> impl std::future::Future<Output = Result<(u64, Value), Error>> + Send + 'static {
        self.request(
            "block.event",
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "event": {"type": "paste", "payload": {"text": text}},
            }),
        )
    }

    /// Send a raw block input event, such as a mouse or focus event.
    /// Type `data` into a terminal block as if the user had typed it. It may
    /// hold escape sequences, such as mouse reports. Queued before this
    /// returns, like [`paste`](Self::paste).
    pub fn write_terminal(
        &self,
        session_id: &str,
        block_id: &str,
        data: &str,
    ) -> impl std::future::Future<Output = Result<(u64, Value), Error>> + Send + 'static {
        self.request(
            "com.superlogical.terminal.write",
            json!({"session_id": session_id, "block_id": block_id, "args": {"data": data}}),
        )
    }

    pub async fn block_event(&self, session_id: &str, block_id: &str, ty: &str, payload: Value) -> Result<(), Error> {
        self.call(
            "block.event",
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "event": {"type": ty, "payload": payload},
            }),
        )
        .await?;
        Ok(())
    }

    /// Type raw bytes into a terminal, as if typed.
    pub async fn write(&self, session_id: &str, block_id: &str, data: &str) -> Result<(), Error> {
        self.call(
            "com.superlogical.terminal.write",
            json!({"session_id": session_id, "block_id": block_id, "args": {"data": data}}),
        )
        .await?;
        Ok(())
    }

    /// Get a terminal's screen as plain text.
    pub async fn format_text(&self, session_id: &str, block_id: &str) -> Result<String, Error> {
        let v = self
            .call(
                "com.superlogical.terminal.format",
                json!({"session_id": session_id, "block_id": block_id}),
            )
            .await?;
        Ok(v.get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }
}

fn route_message(
    inner: &Inner,
    ev_tx: &mpsc::UnboundedSender<ControlEvent>,
    text: &str,
) -> Result<(), Error> {
    let msg: IncomingMessage = serde_json::from_str(text)?;
    match msg.r#type.as_str() {
        "response" => {
            let id = msg.id.unwrap_or_default();
            let Some(tx) = inner.pending.lock().unwrap().remove(&id) else {
                tracing::debug!("response for unknown request {id}");
                return Ok(());
            };
            let seq = msg.seq.unwrap_or(0);
            let result = match msg.error {
                Some(e) => Err(Error::Api(e)),
                None => Ok((seq, msg.payload.unwrap_or(Value::Null))),
            };
            let _ = tx.send(result);
        }
        "event" => {
            let seq = msg.seq.unwrap_or(0);
            let event = ServerEvent::from_value(msg.payload.unwrap_or(Value::Null));
            let _ = ev_tx.send(ControlEvent::Event { seq, event });
        }
        other => tracing::trace!("skipping message of type {other}"),
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct IncomingMessage {
    r#type: String,
    id: Option<String>,
    seq: Option<u64>,
    payload: Option<Value>,
    error: Option<ApiError>,
}

#[derive(serde::Deserialize)]
struct SessionList {
    sessions: Option<Vec<SessionSummary>>,
}

#[derive(serde::Deserialize)]
struct AttachResult {
    view: SessionView,
}

/// Where a new split goes relative to its target.
#[derive(Clone, Copy, Debug)]
pub enum SplitDirection {
    Right,
    Below,
}
