//! Geometry.
//!
//! Moved out of `vnc-core/src/types.rs` unchanged (PRDRDP/02 §2.1).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn area(&self) -> usize {
        self.width as usize * self.height as usize
    }
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
    /// Right edge as `u32`. Wire rectangles come from a server that may put a
    /// 1-pixel rect at x = 65535, where `x + width` on `u16` wraps to 0 and
    /// folds the bound back over the rectangle (a panic in debug builds, a
    /// silently wrong damage region in release).
    fn right(&self) -> u32 {
        self.x as u32 + self.width as u32
    }
    fn bottom(&self) -> u32 {
        self.y as u32 + self.height as u32
    }
    /// Smallest rectangle covering both.
    pub fn union(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        // Widths clamp to `u16::MAX` rather than wrapping: a pair of hostile
        // rects can name a span wider than the struct can hold, and a
        // saturating bound is the least wrong answer.
        Rect::new(
            x0,
            y0,
            x1.saturating_sub(x0 as u32).min(u16::MAX as u32) as u16,
            y1.saturating_sub(y0 as u32).min(u16::MAX as u32) as u16,
        )
    }
    /// Overlapping region of both, or an empty rect when they are disjoint.
    pub fn intersect(&self, other: &Rect) -> Rect {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 as u32 || y1 <= y0 as u32 {
            return Rect::new(0, 0, 0, 0);
        }
        Rect::new(
            x0,
            y0,
            x1.saturating_sub(x0 as u32).min(u16::MAX as u32) as u16,
            y1.saturating_sub(y0 as u32).min(u16::MAX as u32) as u16,
        )
    }
}

/// How many times a session's geometry has changed under an agent.
///
/// `PRDAgentPlug/00 R10`. Two authors found the defect from opposite
/// directions, which is what promoted it from a hypothesis to a finding. A
/// `DesktopResize` arrives and a pointer packet already in flight from
/// `send_input` lands against the NEW framebuffer. A person's next move
/// corrects it within 50 ms because a person is watching. An agent's does not,
/// because the agent is not looking at the screen, it is waiting for a result,
/// and the click it just made landed somewhere it did not choose.
///
/// Starts at [`GeometryGeneration::FIRST`] on the first `Connected` and
/// increments, never resets, for the life of the session (`02 §4.5`). It is
/// not stable across anything: it exists to be compared, and an agent that has
/// lost it reacquires it by observing.
///
/// It lives here rather than beside the counter that mints it because
/// [`AgentIntent::fence`](crate::intent::AgentIntent::fence) carries one and
/// this crate cannot reach into `limb-core` for it (`00 R47a`). The counter
/// itself, `limb_core::fence::GeometryFence`, and the one place the comparison
/// is written, its `admit`, both stayed where they were: they are the plane's
/// live state, not vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GeometryGeneration(u32);

impl GeometryGeneration {
    /// What the counter reads when a session first reaches `Connected`.
    ///
    /// One rather than zero so that a defaulted, never initialised zero in
    /// somebody else's struct can never be mistaken for a live generation.
    pub const FIRST: GeometryGeneration = GeometryGeneration(1);

    /// The raw value, for a wire encoding or a log line.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The next generation. Called only by the fence that owns the counter.
    ///
    /// Saturating rather than wrapping. A session that has resized four
    /// billion times is not a real situation, and a wrap would silently start
    /// admitting stale fences again, which is worse than a counter that sticks
    /// at the top and refuses everything computed before it.
    pub const fn next(self) -> GeometryGeneration {
        GeometryGeneration(self.0.saturating_add(1))
    }
}

impl std::fmt::Display for GeometryGeneration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rectangles come off the wire. A server may put a 1-pixel rect at the
    /// top of the u16 coordinate space, where `x + width` wraps to 0 and every
    /// bound folds back over the rectangle — a panic in debug builds, a
    /// silently wrong damage region in release.
    #[test]
    fn a_rect_at_the_edge_of_the_u16_space_does_not_wrap_its_bounds() {
        let edge = Rect::new(65535, 65535, 1, 1);
        assert_eq!(edge.union(&edge), edge);
        assert_eq!(edge.intersect(&edge), edge);

        let away = Rect::new(0, 0, 1, 1);
        let u = edge.union(&away);
        assert_eq!(u.x, 0);
        assert_eq!(u.y, 0);
        assert_eq!(u.width, 65535, "the span covers both rects: {u:?}");
    }

    #[test]
    fn ordinary_rectangles_still_bound_correctly() {
        let a = Rect::new(10, 10, 5, 5);
        let b = Rect::new(20, 20, 5, 5);
        assert_eq!(a.union(&b), Rect::new(10, 10, 15, 15));
        assert!(a.intersect(&b).is_empty());
        let c = Rect::new(12, 12, 5, 5);
        assert_eq!(a.intersect(&c), Rect::new(12, 12, 3, 3));
    }
}
