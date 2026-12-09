//! Turning touches into gestures: tap, long press (then drag to select),
//! one-finger drag to scroll, and two-finger pinch to zoom.
//!
//! Kept apart from winit so it can be tested with made-up touches.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a finger stays still before it's a long press.
pub const LONG_PRESS: Duration = Duration::from_millis(450);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Start,
    Move,
    End,
    Cancel,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Gesture {
    /// A quick touch that didn't move.
    Tap { x: f64, y: f64 },
    /// A finger held still. Moving it afterwards drags a selection.
    LongPress { x: f64, y: f64 },
    SelectDrag { x: f64, y: f64 },
    SelectEnd { x: f64, y: f64 },
    /// The content should scroll by `lines` (positive is down, as with a
    /// mouse wheel) under the point where the drag started.
    Scroll { x: f64, y: f64, lines: f64 },
    /// Two fingers moved apart (`factor` > 1) or together since the last
    /// pinch event.
    Pinch { factor: f64 },
}

#[derive(Clone, Copy, Debug)]
enum State {
    Idle,
    /// One finger is down and hasn't moved far yet.
    Pending { id: u64, x: f64, y: f64, at: Instant },
    Scrolling { id: u64, x: f64, y: f64, last_y: f64, carry: f64 },
    Selecting { id: u64 },
    Pinching { a: u64, b: u64, last: f64 },
    /// A multi-finger gesture ended; ignore fingers until all are up.
    Done,
}

pub struct Touches {
    down: HashMap<u64, (f64, f64)>,
    state: State,
    /// How far (in pixels) a finger can wander and still tap.
    pub slop: f64,
    /// Pixels of drag per line of scrolling.
    pub line_px: f64,
}

impl Touches {
    pub fn new(slop: f64, line_px: f64) -> Touches {
        Touches { down: HashMap::new(), state: State::Idle, slop, line_px }
    }

    /// Feed one touch event; returns any gestures it completes.
    pub fn event(&mut self, id: u64, phase: Phase, x: f64, y: f64, now: Instant) -> Vec<Gesture> {
        let mut out = Vec::new();
        match phase {
            Phase::Start => {
                self.down.insert(id, (x, y));
                match self.state {
                    State::Idle if self.down.len() == 1 => {
                        self.state = State::Pending { id, x, y, at: now };
                    }
                    State::Pending { id: a, .. } | State::Scrolling { id: a, .. } => {
                        self.state = State::Pinching { a, b: id, last: self.spread(a, id) };
                    }
                    State::Selecting { id: a } => {
                        // A second finger while selecting finishes the
                        // selection where the first one is.
                        let (sx, sy) = self.down.get(&a).copied().unwrap_or((x, y));
                        out.push(Gesture::SelectEnd { x: sx, y: sy });
                        self.state = State::Done;
                    }
                    _ => {}
                }
            }
            Phase::Move => {
                self.down.insert(id, (x, y));
                match &mut self.state {
                    State::Pending { id: p, x: x0, y: y0, .. } if *p == id => {
                        if (x - *x0).hypot(y - *y0) > self.slop {
                            self.state = State::Scrolling { id, x: *x0, y: *y0, last_y: y, carry: 0.0 };
                        }
                    }
                    State::Scrolling { id: p, x: x0, y: y0, last_y, carry } if *p == id => {
                        // Dragging down shows what's above: scroll up.
                        *carry += (*last_y - y) / self.line_px.max(1.0);
                        *last_y = y;
                        let lines = carry.trunc();
                        if lines != 0.0 {
                            *carry -= lines;
                            out.push(Gesture::Scroll { x: *x0, y: *y0, lines });
                        }
                    }
                    State::Selecting { id: p } if *p == id => out.push(Gesture::SelectDrag { x, y }),
                    State::Pinching { a, b, last } if id == *a || id == *b => {
                        let d = match (self.down.get(a), self.down.get(b)) {
                            (Some(p), Some(q)) => (p.0 - q.0).hypot(p.1 - q.1),
                            _ => 0.0,
                        };
                        if *last > 0.0 && d > 0.0 && (d / *last - 1.0).abs() > 0.01 {
                            out.push(Gesture::Pinch { factor: d / *last });
                            *last = d;
                        }
                    }
                    _ => {}
                }
            }
            Phase::End | Phase::Cancel => {
                self.down.remove(&id);
                let cancel = phase == Phase::Cancel;
                match self.state {
                    State::Pending { id: p, x: x0, y: y0, .. } if p == id => {
                        if !cancel {
                            out.push(Gesture::Tap { x: x0, y: y0 });
                        }
                        self.state = State::Idle;
                    }
                    State::Scrolling { id: p, .. } if p == id => self.state = State::Idle,
                    State::Selecting { id: p } if p == id => {
                        out.push(Gesture::SelectEnd { x, y });
                        self.state = State::Idle;
                    }
                    State::Pinching { a, b, .. } if id == a || id == b => self.state = State::Done,
                    _ => {}
                }
                if self.down.is_empty() {
                    self.state = State::Idle;
                }
            }
        }
        out
    }

    /// When a finger that's being held still becomes a long press, if one is.
    pub fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Pending { at, .. } => Some(at + LONG_PRESS),
            _ => None,
        }
    }

    /// Check the clock: a finger held still long enough is a long press.
    pub fn poll(&mut self, now: Instant) -> Option<Gesture> {
        if let State::Pending { id, x, y, at } = self.state {
            if now >= at + LONG_PRESS {
                self.state = State::Selecting { id };
                return Some(Gesture::LongPress { x, y });
            }
        }
        None
    }

    fn spread(&self, a: u64, b: u64) -> f64 {
        match (self.down.get(&a), self.down.get(&b)) {
            (Some(p), Some(q)) => (p.0 - q.0).hypot(p.1 - q.1),
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: u64, base: Instant) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn tap() {
        let now = Instant::now();
        let mut g = Touches::new(10.0, 20.0);
        assert!(g.event(1, Phase::Start, 100.0, 100.0, now).is_empty());
        assert!(g.event(1, Phase::Move, 103.0, 102.0, t(50, now)).is_empty());
        assert_eq!(g.event(1, Phase::End, 103.0, 102.0, t(100, now)), vec![Gesture::Tap { x: 100.0, y: 100.0 }]);
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn drag_scrolls_by_whole_lines() {
        let now = Instant::now();
        let mut g = Touches::new(10.0, 20.0);
        g.event(1, Phase::Start, 50.0, 300.0, now);
        // Past the slop: scrolling starts, measured from here.
        assert!(g.event(1, Phase::Move, 50.0, 315.0, t(10, now)).is_empty());
        // 50px down = 2.5 lines up: two now, the half carried over.
        assert_eq!(
            g.event(1, Phase::Move, 50.0, 365.0, t(20, now)),
            vec![Gesture::Scroll { x: 50.0, y: 300.0, lines: -2.0 }]
        );
        assert_eq!(
            g.event(1, Phase::Move, 50.0, 375.0, t(30, now)),
            vec![Gesture::Scroll { x: 50.0, y: 300.0, lines: -1.0 }]
        );
        // Back up: scroll down.
        assert_eq!(
            g.event(1, Phase::Move, 50.0, 335.0, t(40, now)),
            vec![Gesture::Scroll { x: 50.0, y: 300.0, lines: 2.0 }]
        );
        assert!(g.event(1, Phase::End, 50.0, 335.0, t(50, now)).is_empty());
    }

    #[test]
    fn long_press_then_select() {
        let now = Instant::now();
        let mut g = Touches::new(10.0, 20.0);
        g.event(7, Phase::Start, 10.0, 20.0, now);
        assert_eq!(g.deadline(), Some(now + LONG_PRESS));
        assert_eq!(g.poll(t(100, now)), None);
        assert_eq!(g.poll(now + LONG_PRESS), Some(Gesture::LongPress { x: 10.0, y: 20.0 }));
        assert_eq!(g.poll(now + LONG_PRESS * 2), None);
        assert_eq!(g.event(7, Phase::Move, 80.0, 20.0, t(600, now)), vec![Gesture::SelectDrag { x: 80.0, y: 20.0 }]);
        assert_eq!(g.event(7, Phase::End, 90.0, 20.0, t(700, now)), vec![Gesture::SelectEnd { x: 90.0, y: 20.0 }]);
    }

    #[test]
    fn pinch() {
        let now = Instant::now();
        let mut g = Touches::new(10.0, 20.0);
        g.event(1, Phase::Start, 100.0, 100.0, now);
        g.event(2, Phase::Start, 200.0, 100.0, t(10, now));
        assert_eq!(g.deadline(), None, "two fingers aren't a long press");
        assert_eq!(g.event(2, Phase::Move, 300.0, 100.0, t(20, now)), vec![Gesture::Pinch { factor: 2.0 }]);
        assert_eq!(g.event(1, Phase::Move, 200.0, 100.0, t(30, now)), vec![Gesture::Pinch { factor: 0.5 }]);
        // Lifting one finger ends it; the other doesn't start a tap.
        assert!(g.event(1, Phase::End, 200.0, 100.0, t(40, now)).is_empty());
        assert!(g.event(2, Phase::Move, 250.0, 100.0, t(50, now)).is_empty());
        assert!(g.event(2, Phase::End, 250.0, 100.0, t(60, now)).is_empty());
        assert_eq!(g.event(3, Phase::Start, 1.0, 1.0, t(70, now)), vec![]);
        assert_eq!(g.event(3, Phase::End, 1.0, 1.0, t(80, now)), vec![Gesture::Tap { x: 1.0, y: 1.0 }]);
    }

    #[test]
    fn cancel_is_not_a_tap() {
        let now = Instant::now();
        let mut g = Touches::new(10.0, 20.0);
        g.event(1, Phase::Start, 1.0, 1.0, now);
        assert!(g.event(1, Phase::Cancel, 1.0, 1.0, t(10, now)).is_empty());
    }
}
