//! Splitting a terminal stream into program output and Rex's own messages.
//!
//! After the snapshot, a `rex.data.terminal.v1` stream is everything the
//! terminal's program writes, with Rex messages placed where they are safe to
//! apply. Each is an APC sequence `ESC _ rex1;<nonce>;<json> ESC \`. One whose
//! nonce doesn't match the WELCOME's was printed by a program, so it is passed
//! through untouched like any other output.
//!
//! [`RexMessageFilter`] finds the messages even when a WebSocket message
//! boundary falls inside one, and keeps the order of output and messages, so
//! a resize is applied at exactly the point in the output where the server's
//! terminal resized.

use serde::Deserialize;
use serde_json::Value;

const PREFIX: &[u8] = b"\x1b_rex1;";
const ESC: u8 = 0x1b;
/// A message bigger than this is surely not one of ours.
const MAX_BODY: usize = 1 << 20;

/// A message Rex placed in a terminal stream.
#[derive(Clone, Debug, PartialEq)]
pub enum RexMessage {
    Resize(ResizeMessage),
    Theme(ThemeMessage),
    ChildExited { exit_code: Option<i64> },
    Unknown(Value),
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ResizeMessage {
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub cell_width_px: u32,
    #[serde(default)]
    pub cell_height_px: u32,
    #[serde(default)]
    pub owner: Option<String>,
}

/// The terminal's default colors. Colors left out are the built-in ones.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct ThemeMessage {
    #[serde(default)]
    pub foreground: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    /// Changes to the 256-color palette, as `index=RRGGBB`.
    #[serde(default)]
    pub palette: Option<Vec<String>>,
    #[serde(default)]
    pub scheme: Option<String>,
}

impl ThemeMessage {
    /// Palette overrides as `(index, rgb)`.
    pub fn palette_entries(&self) -> Vec<(u8, [u8; 3])> {
        self.palette
            .iter()
            .flatten()
            .filter_map(|e| {
                let (i, c) = e.split_once('=')?;
                Some((i.trim().parse().ok()?, parse_hex_color(c)?))
            })
            .collect()
    }
}

/// Parse `RRGGBB` or `#RRGGBB`.
pub fn parse_hex_color(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([p(0)?, p(2)?, p(4)?])
}

impl RexMessage {
    fn parse(json: &[u8]) -> Option<RexMessage> {
        let v: Value = serde_json::from_slice(json).ok()?;
        let ty = v.get("type")?.as_str()?.to_string();
        Some(match ty.as_str() {
            "resize" => match serde_json::from_value(v.clone()) {
                Ok(r) => RexMessage::Resize(r),
                Err(_) => RexMessage::Unknown(v),
            },
            "theme" => match serde_json::from_value(v.clone()) {
                Ok(t) => RexMessage::Theme(t),
                Err(_) => RexMessage::Unknown(v),
            },
            "child_exited" => RexMessage::ChildExited {
                exit_code: v.get("exit_code").and_then(Value::as_i64),
            },
            _ => RexMessage::Unknown(v),
        })
    }
}

/// One piece of a filtered stream, in order.
#[derive(Debug, PartialEq)]
pub enum Segment<'a> {
    /// Bytes for the terminal emulator.
    Output(&'a [u8]),
    /// A message from Rex.
    Message(RexMessage),
}

#[derive(Debug)]
enum State {
    /// Passing output through.
    Ground,
    /// Saw a prefix of `ESC _ rex1;`; the bytes are in `held`.
    Prefix,
    /// Inside a Rex APC body; `held` has everything since the ESC.
    Body,
    /// Inside a body, just saw ESC.
    BodyEsc,
}

/// Separates Rex messages from program output. See the module docs.
#[derive(Debug)]
pub struct RexMessageFilter {
    nonce: Vec<u8>,
    state: State,
    held: Vec<u8>,
}

impl RexMessageFilter {
    pub fn new(nonce: u64) -> Self {
        RexMessageFilter {
            nonce: nonce.to_string().into_bytes(),
            state: State::Ground,
            held: Vec::new(),
        }
    }

    /// Feed a chunk of the stream. `emit` receives output and messages in
    /// stream order. Bytes that might begin a message are held until the
    /// next chunk shows whether they do.
    pub fn feed(&mut self, input: &[u8], emit: &mut dyn FnMut(Segment<'_>)) {
        let mut i = 0;
        // Start of the current run of plain output in `input`.
        let mut run_start = 0;
        while i < input.len() {
            match self.state {
                State::Ground => match memchr(ESC, &input[i..]) {
                    None => {
                        i = input.len();
                    }
                    Some(off) => {
                        let esc = i + off;
                        if esc > run_start {
                            emit(Segment::Output(&input[run_start..esc]));
                        }
                        self.held.clear();
                        self.held.push(ESC);
                        self.state = State::Prefix;
                        i = esc + 1;
                        run_start = i;
                    }
                },
                State::Prefix => {
                    let b = input[i];
                    if b == PREFIX[self.held.len()] {
                        self.held.push(b);
                        i += 1;
                        run_start = i;
                        if self.held.len() == PREFIX.len() {
                            self.state = State::Body;
                        }
                    } else {
                        // Not ours: release what we held and look at b again
                        // in ground state (it may be another ESC).
                        emit(Segment::Output(&self.held));
                        self.held.clear();
                        self.state = State::Ground;
                        run_start = i;
                    }
                }
                State::Body => {
                    let b = input[i];
                    i += 1;
                    run_start = i;
                    self.held.push(b);
                    if b == ESC {
                        self.state = State::BodyEsc;
                    } else if self.held.len() > MAX_BODY {
                        emit(Segment::Output(&self.held));
                        self.held.clear();
                        self.state = State::Ground;
                    }
                }
                State::BodyEsc => {
                    let b = input[i];
                    if b == b'\\' {
                        i += 1;
                        run_start = i;
                        self.held.push(b);
                        self.finish(emit);
                    } else {
                        // The APC ended without ST, which a JSON body never
                        // does. Release everything before this ESC as output
                        // and reconsider the ESC itself.
                        let n = self.held.len() - 1;
                        emit(Segment::Output(&self.held[..n]));
                        self.held.clear();
                        self.held.push(ESC);
                        self.state = State::Prefix;
                        run_start = i;
                    }
                }
            }
        }
        if matches!(self.state, State::Ground) && run_start < input.len() {
            emit(Segment::Output(&input[run_start..]));
        }
    }

    /// `held` is a complete `ESC _ rex1; ... ESC \`.
    fn finish(&mut self, emit: &mut dyn FnMut(Segment<'_>)) {
        let body = &self.held[PREFIX.len()..self.held.len() - 2];
        let msg = body
            .iter()
            .position(|&c| c == b';')
            .filter(|&semi| body[..semi] == self.nonce[..])
            .and_then(|semi| RexMessage::parse(&body[semi + 1..]));
        match msg {
            Some(m) => emit(Segment::Message(m)),
            None => emit(Segment::Output(&self.held)),
        }
        self.held.clear();
        self.state = State::Ground;
    }
}

fn memchr(needle: u8, hay: &[u8]) -> Option<usize> {
    hay.iter().position(|&b| b == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Owned {
        Out(Vec<u8>),
        Msg(RexMessage),
    }

    /// Feed `chunks` and merge adjacent output, so tests don't depend on how
    /// output happens to be split.
    fn run(nonce: u64, chunks: &[&[u8]]) -> Vec<Owned> {
        let mut f = RexMessageFilter::new(nonce);
        let mut out: Vec<Owned> = Vec::new();
        for c in chunks {
            f.feed(c, &mut |s| match s {
                Segment::Output(b) => {
                    if let Some(Owned::Out(prev)) = out.last_mut() {
                        prev.extend_from_slice(b);
                    } else {
                        out.push(Owned::Out(b.to_vec()));
                    }
                }
                Segment::Message(m) => out.push(Owned::Msg(m)),
            });
        }
        out
    }

    fn resize(cols: u16, rows: u16) -> RexMessage {
        RexMessage::Resize(ResizeMessage {
            cols,
            rows,
            cell_width_px: 0,
            cell_height_px: 0,
            owner: None,
        })
    }

    const MSG: &[u8] = b"\x1b_rex1;42;{\"type\":\"resize\",\"cols\":80,\"rows\":24}\x1b\\";

    #[test]
    fn plain_output_passes_through() {
        let input = b"hello \x1b[31mred\x1b[0m \x1b_Gf=1;AAAA\x1b\\ done";
        assert_eq!(run(42, &[input]), vec![Owned::Out(input.to_vec())]);
    }

    #[test]
    fn extracts_message_in_order() {
        let mut input = b"before".to_vec();
        input.extend_from_slice(MSG);
        input.extend_from_slice(b"after");
        assert_eq!(
            run(42, &[&input]),
            vec![
                Owned::Out(b"before".to_vec()),
                Owned::Msg(resize(80, 24)),
                Owned::Out(b"after".to_vec())
            ]
        );
    }

    #[test]
    fn every_split_point_gives_the_same_result() {
        let mut input = b"a\x1b[1mb".to_vec();
        input.extend_from_slice(MSG);
        input.extend_from_slice(b"\x1b_rex1;7;{\"type\":\"resize\"}\x1b\\"); // wrong nonce
        input.extend_from_slice(b"\x1b\x1b_rex");
        input.extend_from_slice(MSG);
        input.extend_from_slice(b"\x1b_rex1;42;{\"type\":\"child_exited\",\"exit_code\":3}\x1b\\z\x1b");
        let whole = run(42, &[&input]);
        for split in 0..=input.len() {
            for split2 in split..=input.len() {
                let got = run(42, &[&input[..split], &input[split..split2], &input[split2..]]);
                if split2 == input.len() {
                    // The trailing ESC is held until more input arrives.
                }
                assert_eq!(got, whole, "split at {split},{split2}");
            }
        }
        // The final ESC stays held, so it's not in the output yet.
        assert_eq!(
            whole,
            vec![
                Owned::Out(b"a\x1b[1mb".to_vec()),
                Owned::Msg(resize(80, 24)),
                Owned::Out(b"\x1b_rex1;7;{\"type\":\"resize\"}\x1b\\\x1b\x1b_rex".to_vec()),
                Owned::Msg(resize(80, 24)),
                Owned::Msg(RexMessage::ChildExited { exit_code: Some(3) }),
                Owned::Out(b"z".to_vec()),
            ]
        );
    }

    #[test]
    fn unterminated_apc_is_released() {
        let out = run(42, &[b"\x1b_rex1;42;{\"type\"\x1b[0m!"]);
        assert_eq!(out, vec![Owned::Out(b"\x1b_rex1;42;{\"type\"\x1b[0m!".to_vec())]);
    }

    #[test]
    fn parses_theme() {
        let out = run(
            1,
            &[b"\x1b_rex1;1;{\"type\":\"theme\",\"foreground\":\"#d6deeb\",\"background\":\"011627\",\"palette\":[\"1=#ef5350\",\"bad\"]}\x1b\\"],
        );
        let Owned::Msg(RexMessage::Theme(t)) = &out[0] else {
            panic!("{out:?}")
        };
        assert_eq!(parse_hex_color(t.background.as_deref().unwrap()), Some([1, 0x16, 0x27]));
        assert_eq!(t.palette_entries(), vec![(1, [0xef, 0x53, 0x50])]);
    }
}
