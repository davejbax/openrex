//! Typed shapes of the API's messages, results, and events (API revision 31).
//!
//! Every struct ignores fields it doesn't know, and most fields are optional,
//! because newer servers add fields and leave others out.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The flavor that makes a block running the user's shell.
pub const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
/// The creator of terminal blocks.
pub const TERMINAL_CREATOR: &str = "com.superlogical.terminal";

#[derive(Clone, Debug, Deserialize)]
pub struct Welcome {
    pub r#type: String,
    pub protocol: String,
    #[serde(default)]
    pub limits: Option<Limits>,
    #[serde(default)]
    pub client: Option<WelcomeClient>,
    #[serde(default)]
    pub api_revision: u32,
    #[serde(default)]
    pub api_server_revision: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Limits {
    pub max_message_bytes: u64,
}

#[derive(Clone, Deserialize)]
pub struct WelcomeClient {
    pub id: String,
    pub reconnect_token: String,
    #[serde(default)]
    pub resumed: bool,
}

impl std::fmt::Debug for WelcomeClient {
    // The reconnect token is a secret; never log it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WelcomeClient")
            .field("id", &self.id)
            .field("resumed", &self.resumed)
            .finish_non_exhaustive()
    }
}

/// An error result from a method call.
#[derive(Clone, Debug, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ApiError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub status: u16,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SessionView {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub active_window_id: Option<String>,
    #[serde(default)]
    pub windows: Option<Vec<WindowView>>,
}

impl SessionView {
    pub fn windows(&self) -> &[WindowView] {
        self.windows.as_deref().unwrap_or_default()
    }

    pub fn active_window(&self) -> Option<&WindowView> {
        let id = self.active_window_id.as_deref()?;
        self.windows().iter().find(|w| w.window_id.as_deref() == Some(id))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WindowView {
    #[serde(default)]
    pub window_id: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub focused_block_id: Option<String>,
    #[serde(default)]
    pub zoomed_block_id: Option<String>,
    #[serde(default)]
    pub tiled_zoomed_block_id: Option<String>,
    #[serde(default)]
    pub layers: Option<Vec<LayerView>>,
}

impl WindowView {
    pub fn layers(&self) -> &[LayerView] {
        self.layers.as_deref().unwrap_or_default()
    }

    /// Every block placed in the window, from back to front.
    pub fn blocks(&self) -> impl Iterator<Item = &BlockView> {
        self.layers().iter().flat_map(|l| l.blocks())
    }

    pub fn block(&self, id: &str) -> Option<&BlockView> {
        self.blocks().find(|b| b.block_id.as_deref() == Some(id))
    }

    /// Where each visible block sits, as `[x, y, w, h]` fractions of the
    /// window, drawn in this order (back to front). Honors zoom and hides
    /// minimized layers.
    pub fn placements(&self) -> Vec<(String, [f64; 4])> {
        let full = [0.0, 0.0, 1.0, 1.0];
        let mut out = Vec::new();
        let tiled_zoom = self.tiled_zoomed_block_id.clone();
        for (i, layer) in self.layers().iter().enumerate() {
            if layer.state.as_deref() == Some("minimized") {
                continue;
            }
            if i == 0 && layer.kind != "floating" {
                if let Some(z) = &tiled_zoom {
                    out.push((z.clone(), full));
                    continue;
                }
            }
            if let Some(layout) = &layer.layout {
                layout.collect_leaves(&mut out);
            }
        }
        // A zoomed floating block covers everything.
        if let Some(z) = &self.zoomed_block_id {
            if Some(z) != tiled_zoom.as_ref() {
                out.retain(|(b, _)| b != z);
                out.push((z.clone(), full));
            }
        }
        out
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct LayerView {
    #[serde(default)]
    pub layer_id: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub bounds: Option<[f64; 4]>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub layout: Option<LayoutNode>,
    #[serde(default)]
    pub blocks: Option<Vec<BlockView>>,
}

impl LayerView {
    pub fn blocks(&self) -> &[BlockView] {
        self.blocks.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct LayoutNode {
    #[serde(default)]
    pub rect: Option<[f64; 4]>,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub split: Option<Box<SplitNode>>,
}

impl LayoutNode {
    fn collect_leaves(&self, out: &mut Vec<(String, [f64; 4])>) {
        if let Some(b) = &self.block_id {
            out.push((b.clone(), self.rect.unwrap_or([0.0, 0.0, 1.0, 1.0])));
        } else if let Some(s) = &self.split {
            s.before.collect_leaves(out);
            s.after.collect_leaves(out);
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SplitNode {
    #[serde(default)]
    pub split_id: Option<String>,
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub ratio: f64,
    pub before: LayoutNode,
    pub after: LayoutNode,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct BlockView {
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub creator_name: String,
    #[serde(default)]
    pub flavor: String,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub owner: Option<String>,
}

impl BlockView {
    pub fn is_terminal(&self) -> bool {
        self.creator_name == TERMINAL_CREATOR
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct CreateSessionResult {
    pub session_id: String,
    #[serde(default)]
    pub initial_windows: Option<Vec<NewWindowResult>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct NewWindowResult {
    #[serde(default)]
    pub window_id: Option<String>,
    #[serde(default)]
    pub block_ids: Option<Vec<Option<String>>>,
    #[serde(default)]
    pub revision: u64,
}

#[derive(Clone, Deserialize)]
pub struct DataTicket {
    pub ticket: String,
    #[serde(default)]
    pub expires_in_ms: u64,
}

impl std::fmt::Debug for DataTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataTicket").finish_non_exhaustive()
    }
}

/// A key event for `client.key`. Field meanings follow the API reference:
/// `key` is the physical key (W3C `KeyboardEvent.code` in snake_case).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: String,
    pub mods: String,
    pub consumed_mods: String,
    pub text: String,
    pub unshifted_codepoint: u32,
    pub composing: bool,
    pub action: String,
}

/// A server event: its name and fields. Session events are unwrapped from
/// their `session_event` envelope into [`ServerEvent::Session`].
#[derive(Clone, Debug)]
pub enum ServerEvent {
    Session {
        session_id: String,
        event: SessionEvent,
    },
    SessionCreated(SessionSummary),
    SessionDestroyed {
        session_id: String,
    },
    Other {
        r#type: String,
        payload: Value,
    },
}

#[derive(Clone, Debug)]
pub enum SessionEvent {
    ViewChanged { revision: u64 },
    BlockClosed { block_id: String },
    BlockOwnerChanged { block_id: String, owner: Option<String> },
    LabelChanged { label: String },
    BlockEvent { block_id: String, name: String, payload: Value },
    Other { r#type: String, payload: Value },
}

impl ServerEvent {
    pub fn from_value(v: Value) -> ServerEvent {
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("").to_string();
        let payload = v.get("payload").cloned().unwrap_or(Value::Null);
        let s = |p: &Value, k: &str| p.get(k).and_then(Value::as_str).map(str::to_string);
        match ty.as_str() {
            "session_event" => {
                let session_id = s(&payload, "session_id").unwrap_or_default();
                let ev = payload.get("event").cloned().unwrap_or(Value::Null);
                ServerEvent::Session {
                    session_id,
                    event: SessionEvent::from_value(ev),
                }
            }
            "session_created" => match payload
                .get("session")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
            {
                Some(sum) => ServerEvent::SessionCreated(sum),
                None => ServerEvent::Other { r#type: ty, payload },
            },
            "session_destroyed" => ServerEvent::SessionDestroyed {
                session_id: s(&payload, "session_id").unwrap_or_default(),
            },
            _ => ServerEvent::Other { r#type: ty, payload },
        }
    }
}

impl SessionEvent {
    pub fn from_value(v: Value) -> SessionEvent {
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("").to_string();
        let p = v.get("payload").cloned().unwrap_or(Value::Null);
        let s = |k: &str| p.get(k).and_then(Value::as_str).map(str::to_string);
        match ty.as_str() {
            "session_view_changed" => SessionEvent::ViewChanged {
                revision: p.get("revision").and_then(Value::as_u64).unwrap_or(0),
            },
            "block_closed" => SessionEvent::BlockClosed {
                block_id: s("block_id").unwrap_or_default(),
            },
            "block_owner_changed" => SessionEvent::BlockOwnerChanged {
                block_id: s("block_id").unwrap_or_default(),
                owner: s("owner"),
            },
            "session_label_changed" => SessionEvent::LabelChanged {
                label: s("label").unwrap_or_default(),
            },
            "block_event" => SessionEvent::BlockEvent {
                block_id: s("block_id").unwrap_or_default(),
                name: s("name").unwrap_or_default(),
                payload: p.get("payload").cloned().unwrap_or(Value::Null),
            },
            _ => SessionEvent::Other { r#type: ty, payload: p },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_view_and_placements() {
        let v: SessionView = serde_json::from_value(json!({
          "revision": 7, "session_id": "session:1", "label": "work",
          "active_window_id": "window:1",
          "windows": [{
            "window_id": "window:1", "label": "editor", "focused_block_id": "block:a",
            "layers": [{
              "layer_id": "layer:1", "kind": "tiled", "bounds": [0,0,1,1],
              "layout": {"rect": [0,0,1,1], "split": {
                "split_id": "split:1", "direction": "horizontal", "ratio": 0.5,
                "before": {"rect": [0,0,0.5,1], "block_id": "block:a"},
                "after": {"rect": [0.5,0,0.5,1], "block_id": "block:b"}}},
              "blocks": [
                {"block_id": "block:a", "creator_name": "com.superlogical.terminal"},
                {"block_id": "block:b", "creator_name": "com.superlogical.terminal", "future": 1}
              ]
            }]
          }]
        }))
        .unwrap();
        let w = v.active_window().unwrap();
        let p = w.placements();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1], ("block:b".to_string(), [0.5, 0.0, 0.5, 1.0]));
        assert!(w.block("block:b").unwrap().is_terminal());
    }

    #[test]
    fn zoom_covers_window() {
        let w: WindowView = serde_json::from_value(json!({
            "window_id": "window:1", "tiled_zoomed_block_id": "block:b",
            "zoomed_block_id": "block:b",
            "layers": [{"layer_id": "l", "kind": "tiled", "bounds": [0,0,1,1],
              "layout": {"rect": [0,0,1,1], "split": {"direction": "vertical", "ratio": 0.5,
                "before": {"rect": [0,0,1,0.5], "block_id": "block:a"},
                "after": {"rect": [0,0.5,1,0.5], "block_id": "block:b"}}},
              "blocks": []}]
        }))
        .unwrap();
        assert_eq!(w.placements(), vec![("block:b".to_string(), [0.0, 0.0, 1.0, 1.0])]);
    }

    #[test]
    fn parses_session_events() {
        let e = ServerEvent::from_value(json!({
            "type": "session_event",
            "payload": {"session_id": "session:1",
              "event": {"type": "session_view_changed", "payload": {"revision": 9}}}
        }));
        match e {
            ServerEvent::Session { session_id, event: SessionEvent::ViewChanged { revision } } => {
                assert_eq!(session_id, "session:1");
                assert_eq!(revision, 9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
