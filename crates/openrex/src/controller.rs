//! The network side of an open session.
//!
//! A [`SessionController`] runs on the Tokio runtime. It owns the control
//! connection, keeps the session's view current, opens a data stream for
//! every visible terminal, and carries out what the UI asks for. It reports
//! back to the UI through a [`UiSink`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rex_client::{
    ClientInfo, Connector, ControlClient, ControlEvent, DataEnd, DataStream, Error, KeyEvent,
    ServerEvent, SessionEvent, SessionSummary, SessionView, SplitDirection, TERMINAL_SUBPROTOCOL,
};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::pane::{Pane, PaneStatus};

/// Events for the UI.
pub enum UiEvent {
    /// The launcher's connection attempt finished.
    Connected(Result<Connection, String>),
    /// A session is open; the UI should switch to it.
    SessionOpened {
        session_id: String,
        cmd: mpsc::UnboundedSender<Command>,
    },
    /// The session's layout changed.
    View(SessionView),
    /// A pane for a visible terminal exists (it may still be connecting).
    PaneOpened(Arc<Pane>),
    PaneClosed(String),
    /// Something to tell the user, or None to clear it.
    Status(Option<String>),
    /// The session is gone (destroyed, or the server can't be reached).
    SessionEnded(String),
    /// A pane has new content.
    Redraw,
    /// A program copied text to the clipboard (OSC 52).
    Clipboard(String),
}

/// Delivers [`UiEvent`]s to the UI and wakes it.
pub type UiSink = Arc<dyn Fn(UiEvent) + Send + Sync>;

/// An open control connection, before a session is chosen.
pub struct Connection {
    pub connector: Arc<Connector>,
    pub client: ControlClient,
    pub events: mpsc::UnboundedReceiver<ControlEvent>,
    pub sessions: Vec<SessionSummary>,
    pub info: ClientInfo,
}

impl Connection {
    pub async fn open(connector: Arc<Connector>, info: ClientInfo) -> Result<Connection, String> {
        let (client, events) = ControlClient::connect(&connector, &info, None)
            .await
            .map_err(|e| explain(&connector, e))?;
        let sessions = client.list_sessions().await.map_err(|e| e.to_string())?;
        Ok(Connection {
            connector,
            client,
            events,
            sessions,
            info,
        })
    }
}

fn explain(connector: &Connector, e: Error) -> String {
    match connector.ssh_diagnostics() {
        Some(d) => format!("{e}\n{d}"),
        None => e.to_string(),
    }
}

/// What the UI asks the controller to do.
#[derive(Debug)]
pub enum Command {
    Key { block_id: String, key: KeyEvent },
    Paste { block_id: String, text: String },
    /// Bytes for the terminal's program, such as mouse reports.
    Write { block_id: String, data: String },
    /// The UI's size for a pane, in cells and pixels per cell.
    Resize { block_id: String, cols: u16, rows: u16, cell: (u16, u16) },
    FocusBlock(String),
    FocusWindow(String),
    NewWindow,
    Split { block_id: String, direction: SplitDirection },
    CloseBlock(String),
    /// Make this client the owner of the visible blocks, so they follow its
    /// size. Sent when the app's window gains focus.
    TakeOwnership,
    /// Leave the session; it keeps running on the server.
    Detach,
}

/// Which session to open.
pub enum SessionChoice {
    Existing(String),
    New(Option<String>),
}

struct StreamHandle {
    pane: Arc<Pane>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

pub struct SessionController {
    connector: Arc<Connector>,
    info: ClientInfo,
    client: Arc<Mutex<ControlClient>>,
    session_id: String,
    view: SessionView,
    streams: HashMap<String, StreamHandle>,
    sizes: HashMap<String, (u16, u16, (u16, u16))>,
    ui: UiSink,
    notify: Arc<dyn Fn() + Send + Sync>,
    reconnect_token: Option<String>,
    /// View fetches run beside the command loop, so typing never waits for
    /// one; results arrive here.
    view_tx: mpsc::UnboundedSender<Result<SessionView, Error>>,
    view_rx: Option<mpsc::UnboundedReceiver<Result<SessionView, Error>>>,
    view_fetching: bool,
    /// The newest view revision the server announced.
    view_wanted: u64,
}

impl SessionController {
    /// Open (or create) a session on `conn` and run it until the UI detaches
    /// or the session ends.
    pub fn spawn(rt: &tokio::runtime::Handle, conn: Connection, choice: SessionChoice, ui: UiSink) {
        rt.spawn(async move {
            let (tx, rx) = mpsc::unbounded_channel();
            let session_id = match choice {
                SessionChoice::Existing(id) => id,
                SessionChoice::New(label) => match conn.client.create_session(label.as_deref()).await {
                    Ok(r) => r.session_id,
                    Err(e) => {
                        ui(UiEvent::SessionEnded(format!("couldn't create a session: {e}")));
                        return;
                    }
                },
            };
            let notify = {
                let ui = ui.clone();
                Arc::new(move || ui(UiEvent::Redraw)) as Arc<dyn Fn() + Send + Sync>
            };
            let (view_tx, view_rx) = mpsc::unbounded_channel();
            let mut c = SessionController {
                view_tx,
                view_rx: Some(view_rx),
                view_fetching: false,
                view_wanted: 0,
                connector: conn.connector,
                info: conn.info,
                reconnect_token: conn.client.welcome().client.as_ref().map(|c| c.reconnect_token.clone()),
                client: Arc::new(Mutex::new(conn.client)),
                session_id: session_id.clone(),
                view: SessionView::default(),
                streams: HashMap::new(),
                sizes: HashMap::new(),
                ui: ui.clone(),
                notify,
            };
            ui(UiEvent::SessionOpened {
                session_id,
                cmd: tx,
            });
            let reason = c.run(conn.events, rx).await;
            c.stop_all_streams().await;
            if let Some(reason) = reason {
                (c.ui)(UiEvent::SessionEnded(reason));
            }
        });
    }

    /// Fetch the session's view in the background, unless a fetch is
    /// already running (when it lands, a newer revision fetches again).
    fn fetch_view(&mut self) {
        if self.view_fetching {
            return;
        }
        self.view_fetching = true;
        let (client, sid, tx) = (self.client(), self.session_id.clone(), self.view_tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(client.view(&sid).await);
        });
    }

    /// A program in a terminal copied text with OSC 52. The server can't
    /// reach the user's clipboard, so it sends the text (or, when it's too
    /// large for the event, an ID to read it with `clipboard_read`).
    fn clipboard_written(&self, block_id: String, payload: serde_json::Value) {
        if let Some(text) = payload.get("text").and_then(|t| t.as_str()) {
            (self.ui)(UiEvent::Clipboard(text.to_string()));
            return;
        }
        let bytes = payload.get("bytes").and_then(|b| b.as_u64()).unwrap_or(0);
        if bytes == 0 {
            return;
        }
        let mut id = payload.get("id").and_then(|i| i.as_u64()).unwrap_or(0);
        let (client, sid, ui) = (self.client(), self.session_id.clone(), self.ui.clone());
        tokio::spawn(async move {
            let mut text = String::new();
            loop {
                let r = client
                    .call(
                        "com.superlogical.terminal.clipboard_read",
                        json!({"session_id": sid, "block_id": block_id,
                               "args": {"id": id, "offset": text.len()}}),
                    )
                    .await;
                let r = match r {
                    Ok(r) => r,
                    Err(e) => return tracing::warn!("reading copied text: {e}"),
                };
                // Read every part from the same copy.
                id = r.get("id").and_then(|i| i.as_u64()).unwrap_or(id);
                let data = r.get("data").and_then(|d| d.as_str()).unwrap_or("");
                text.push_str(data);
                if r.get("eof").and_then(|e| e.as_bool()).unwrap_or(true) || data.is_empty() {
                    break;
                }
            }
            ui(UiEvent::Clipboard(text));
        });
    }

    fn client(&self) -> ControlClient {
        self.client.lock().unwrap().clone()
    }

    /// Returns why the session ended, or None if the UI detached.
    async fn run(
        &mut self,
        mut events: mpsc::UnboundedReceiver<ControlEvent>,
        mut cmds: mpsc::UnboundedReceiver<Command>,
    ) -> Option<String> {
        if let Err(e) = self.attach().await {
            return Some(format!("couldn't open the session: {e}"));
        }
        let mut views = self.view_rx.take().expect("run is called once");
        loop {
            tokio::select! {
                Some(r) = views.recv() => {
                    self.view_fetching = false;
                    match r {
                        Ok(v) => {
                            let rev = v.revision;
                            self.apply_view(v).await;
                            if self.view_wanted > rev {
                                self.fetch_view();
                            }
                        }
                        Err(e) if e.api_code() == Some("session_not_found") => {
                            return Some("the session was closed".into());
                        }
                        Err(e) => tracing::warn!("session.view: {e}"),
                    }
                }
                ev = events.recv() => match ev {
                    Some(ControlEvent::Event { event, .. }) => {
                        if let Some(end) = self.on_event(event).await {
                            return Some(end);
                        }
                    }
                    closed @ (Some(ControlEvent::Closed { .. }) | None) => {
                        let reason = match closed { Some(ControlEvent::Closed { reason }) => reason, _ => "closed".into() };
                        tracing::warn!("control connection lost: {reason}");
                        match self.reconnect().await {
                            Ok(new_events) => events = new_events,
                            Err(e) => return Some(format!("lost the connection to the server: {e}")),
                        }
                    }
                },
                cmd = cmds.recv() => match cmd {
                    None | Some(Command::Detach) => {
                        let client = self.client();
                        let _ = client.detach(&self.session_id).await;
                        client.close();
                        return None;
                    }
                    Some(cmd) => self.on_command(cmd).await,
                },
            }
        }
    }

    async fn attach(&mut self) -> Result<(), Error> {
        let client = self.client();
        let (_, view) = client.attach(&self.session_id).await?;
        self.apply_view(view).await;
        self.take_ownership().await;
        Ok(())
    }

    /// Reconnect after the control connection dropped, continuing the same
    /// client if the server still has it.
    async fn reconnect(&mut self) -> Result<mpsc::UnboundedReceiver<ControlEvent>, String> {
        let mut delay = Duration::from_millis(250);
        let mut last_err = String::new();
        for attempt in 0..8 {
            (self.ui)(UiEvent::Status(Some(format!(
                "Connection lost. Reconnecting{}…",
                if attempt > 0 { format!(" (attempt {})", attempt + 1) } else { String::new() }
            ))));
            match ControlClient::connect(&self.connector, &self.info, self.reconnect_token.as_deref()).await {
                Ok((client, events)) => {
                    let resumed = client.welcome().client.as_ref().is_some_and(|c| c.resumed);
                    self.reconnect_token = client.welcome().client.as_ref().map(|c| c.reconnect_token.clone());
                    *self.client.lock().unwrap() = client;
                    if !resumed {
                        // A new client: the old one's streams are gone.
                        self.stop_all_streams().await;
                    }
                    match self.attach().await {
                        Ok(()) => {
                            (self.ui)(UiEvent::Status(None));
                            return Ok(events);
                        }
                        Err(e) if e.api_code() == Some("session_not_found") => {
                            return Err("the session no longer exists".into());
                        }
                        Err(e) => last_err = e.to_string(),
                    }
                }
                Err(e) => last_err = explain(&self.connector, e),
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
        Err(last_err)
    }

    async fn on_event(&mut self, ev: ServerEvent) -> Option<String> {
        match ev {
            ServerEvent::Session { session_id, event } if session_id == self.session_id => match event {
                SessionEvent::ViewChanged { revision } if revision > self.view.revision => {
                    self.view_wanted = self.view_wanted.max(revision);
                    self.fetch_view();
                }
                SessionEvent::BlockClosed { block_id } => self.stop_stream(&block_id).await,
                SessionEvent::BlockEvent { block_id, name, payload } if name == "clipboard_written" => {
                    self.clipboard_written(block_id, payload)
                }
                _ => {}
            },
            ServerEvent::SessionDestroyed { session_id } if session_id == self.session_id => {
                return Some("the session was closed".into());
            }
            _ => {}
        }
        None
    }

    async fn apply_view(&mut self, view: SessionView) {
        if view.revision < self.view.revision && self.view.session_id.is_some() {
            return;
        }
        let visible: Vec<String> = view
            .active_window()
            .map(|w| {
                w.placements()
                    .into_iter()
                    .filter(|(id, _)| w.block(id).is_some_and(|b| b.is_terminal()))
                    .map(|(id, _)| id)
                    .collect()
            })
            .unwrap_or_default();
        let visible_set: HashSet<&String> = visible.iter().collect();

        let gone: Vec<String> = self
            .streams
            .keys()
            .filter(|k| !visible_set.contains(k))
            .cloned()
            .collect();
        for id in gone {
            self.stop_stream(&id).await;
        }
        self.view = view.clone();
        (self.ui)(UiEvent::View(view));
        let mut new_blocks = Vec::new();
        for id in visible {
            if !self.streams.contains_key(&id) {
                self.start_stream(id.clone());
                new_blocks.push(id);
            }
        }
        if !new_blocks.is_empty() {
            let _ = self
                .client()
                .own_blocks(&self.session_id, &new_blocks, true)
                .await;
            for id in &new_blocks {
                if let Some(&(cols, rows, cell)) = self.sizes.get(id) {
                    let _ = self
                        .client()
                        .resize_terminal(&self.session_id, id, cols, rows, Some(cell))
                        .await;
                }
            }
        }
    }

    fn start_stream(&mut self, block_id: String) {
        let pane = Pane::new(block_id.clone(), self.notify.clone());
        (self.ui)(UiEvent::PaneOpened(pane.clone()));
        let (stop_tx, stop_rx) = oneshot::channel();
        let task = tokio::spawn(run_stream(
            self.client.clone(),
            self.connector.clone(),
            self.session_id.clone(),
            pane.clone(),
            stop_rx,
        ));
        self.streams.insert(
            block_id,
            StreamHandle {
                pane,
                stop: Some(stop_tx),
                task,
            },
        );
    }

    async fn stop_stream(&mut self, block_id: &str) {
        if let Some(mut h) = self.streams.remove(block_id) {
            if let Some(stop) = h.stop.take() {
                let _ = stop.send(());
            }
            // Give it a moment to close cleanly, so the server frees the
            // stream instead of holding it for a resume.
            if tokio::time::timeout(Duration::from_secs(2), &mut h.task).await.is_err() {
                h.task.abort();
            }
            drop(h.pane);
            (self.ui)(UiEvent::PaneClosed(block_id.to_string()));
        }
    }

    async fn stop_all_streams(&mut self) {
        let ids: Vec<String> = self.streams.keys().cloned().collect();
        for id in ids {
            self.stop_stream(&id).await;
        }
    }

    fn visible_blocks(&self) -> Vec<String> {
        self.streams.keys().cloned().collect()
    }

    async fn take_ownership(&self) {
        let blocks = self.visible_blocks();
        if blocks.is_empty() {
            return;
        }
        let client = self.client();
        if let Err(e) = client.own_blocks(&self.session_id, &blocks, true).await {
            tracing::debug!("own_block: {e}");
        }
        for id in blocks {
            if let Some(&(cols, rows, cell)) = self.sizes.get(&id) {
                let _ = client
                    .resize_terminal(&self.session_id, &id, cols, rows, Some(cell))
                    .await;
            }
        }
    }

    async fn on_command(&mut self, cmd: Command) {
        let client = self.client();
        let sid = self.session_id.clone();
        // Fire-and-forget for input: the request is queued now (keeping keys
        // in order) and its result is only logged.
        let log = |what: &'static str, f: std::pin::Pin<Box<dyn std::future::Future<Output = Result<(u64, serde_json::Value), Error>> + Send>>| {
            tokio::spawn(async move {
                if let Err(e) = f.await {
                    tracing::warn!("{what}: {e}");
                }
            });
        };
        match cmd {
            Command::Key { block_id, key } => log("client.key", Box::pin(client.send_key(&sid, &block_id, &key))),
            Command::Paste { block_id, text } => log("paste", Box::pin(client.paste(&sid, &block_id, &text))),
            Command::Write { block_id, data } => {
                log("terminal.write", Box::pin(client.write_terminal(&sid, &block_id, &data)))
            }
            Command::Resize { block_id, cols, rows, cell } => {
                let prev = self.sizes.insert(block_id.clone(), (cols, rows, cell));
                if prev != Some((cols, rows, cell)) && self.streams.contains_key(&block_id) {
                    if let Err(e) = client.resize_terminal(&sid, &block_id, cols, rows, Some(cell)).await {
                        tracing::debug!("resize: {e}");
                    }
                }
            }
            Command::FocusBlock(b) => log(
                "focus",
                Box::pin(client.request("session.focus_block", json!({"session_id": sid, "block_id": b}))),
            ),
            Command::FocusWindow(w) => log(
                "focus window",
                Box::pin(client.request("session.focus_window", json!({"session_id": sid, "window_id": w}))),
            ),
            Command::NewWindow => {
                if let Err(e) = client.new_window(&sid).await {
                    (self.ui)(UiEvent::Status(Some(format!("couldn't open a tab: {e}"))));
                }
            }
            Command::Split { block_id, direction } => {
                if let Err(e) = client.new_split(&sid, &block_id, direction).await {
                    (self.ui)(UiEvent::Status(Some(format!("couldn't split: {e}"))));
                }
            }
            Command::CloseBlock(b) => {
                if let Err(e) = client.close_block(&sid, &b).await {
                    tracing::warn!("close: {e}");
                }
            }
            Command::TakeOwnership => self.take_ownership().await,
            Command::Detach => unreachable!(),
        }
    }
}

/// Stream one terminal into its pane until told to stop or the block closes.
/// A dropped connection is resumed; if that fails, the stream starts over
/// with a fresh snapshot.
async fn run_stream(
    client: Arc<Mutex<ControlClient>>,
    connector: Arc<Connector>,
    session_id: String,
    pane: Arc<Pane>,
    mut stop: oneshot::Receiver<()>,
) {
    let block_id = pane.block_id.clone();
    let mut failures = 0u32;
    'fresh: loop {
        let c = client.lock().unwrap().clone();
        let opened = async {
            let ticket = c.data_connect_terminal(&session_id, &block_id).await?;
            DataStream::open(&connector, &ticket.ticket, TERMINAL_SUBPROTOCOL).await
        };
        let mut stream = tokio::select! {
            r = opened => match r {
                Ok(s) => s,
                Err(e) => {
                    failures += 1;
                    if matches!(e.api_code(), Some("not_found" | "session_not_found")) || failures > 5 {
                        pane.set_status(PaneStatus::Error(e.to_string()));
                        return;
                    }
                    tracing::warn!(block = %block_id, "opening stream: {e}");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(300 * failures as u64)) => continue 'fresh,
                        _ = &mut stop => return,
                    }
                }
            },
            _ = &mut stop => return,
        };
        let welcome = *stream.welcome();
        let tx = pane.start_stream(welcome.nonce);
        loop {
            let end = loop {
                tokio::select! {
                    chunk = stream.next_chunk() => match chunk {
                        Ok(b) => { let _ = tx.send(b); }
                        Err(end) => break end,
                    },
                    _ = &mut stop => {
                        stream.close().await;
                        return;
                    }
                }
            };
            match end {
                DataEnd::BlockClosed | DataEnd::Ended => {
                    drop(tx);
                    return;
                }
                DataEnd::ReconnectRequired => {
                    failures = 0;
                    continue 'fresh;
                }
                DataEnd::Dropped(why) => {
                    tracing::info!(block = %block_id, "data connection dropped ({why}); resuming");
                    let token = stream.welcome().reconnect_token;
                    let received = stream.received();
                    let resumed = tokio::select! {
                        r = DataStream::resume(&connector, TERMINAL_SUBPROTOCOL, &token, received) => r,
                        _ = &mut stop => return,
                    };
                    match resumed {
                        Ok(s) => {
                            stream = s;
                            continue;
                        }
                        Err(e) => {
                            tracing::info!(block = %block_id, "resume failed ({e}); starting over");
                            failures += 1;
                            // Starting over drops `tx`, which ends this
                            // stream's worker; the next one replaces it.
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(300 * failures as u64)) => continue 'fresh,
                                _ = &mut stop => return,
                            }
                        }
                    }
                }
            }
        }
    }
}
