//! When the floating session toolbar shows. It never opens because the pointer
//! came near: it opens from a small handle at the edge or with Ctrl+Alt+Home,
//! and goes away once the pointer has left it, so the remote screen under it
//! stays usable.

use egui::{Pos2, Rect, Vec2, vec2};
use peek_store::ToolbarSettings;

/// Clickable size of the handle; the drawn pill is slimmer.
pub const HANDLE: Vec2 = vec2(60.0, 12.0);
/// The handle shows while the pointer is this close to its edge.
const NEAR: f32 = 48.0;
/// How far the pointer may stray from the open toolbar, and for how long.
const MARGIN: f32 = 24.0;
const LINGER: f64 = 0.7;

#[derive(Default)]
pub struct Toolbar {
    pub open: bool,
    pub pinned: bool,
    /// The session had the keyboard when the toolbar opened and gets it back.
    pub refocus: bool,
    /// Where the open toolbar was last drawn.
    pub rect: Option<Rect>,
    /// The pointer has been on the toolbar, so leaving it closes it.
    visited: bool,
    away_since: Option<f64>,
    /// Handle or title being dragged: pointer x minus the center of the dragged thing.
    drag: Option<f32>,
}

impl Toolbar {
    pub fn visible(&self) -> bool {
        self.open || self.pinned
    }

    pub fn show(&mut self, by_pointer: bool, session_focused: bool) {
        self.open = true;
        self.refocus = session_focused;
        self.rect = None;
        self.visited = by_pointer;
        self.away_since = None;
    }

    /// Close the toolbar; true if the session should get the keyboard back.
    pub fn close(&mut self) -> bool {
        self.open = false;
        self.away_since = None;
        std::mem::take(&mut self.refocus)
    }

    /// Whether the open toolbar should close now. `busy` holds it open: a
    /// button is down or one of its menus is showing.
    pub fn should_close(&mut self, pointer: Option<Pos2>, busy: bool, now: f64) -> bool {
        let Some(rect) = self.rect else { return false };
        let inside = pointer.is_some_and(|p| rect.expand(MARGIN).contains(p));
        self.visited |= inside;
        if inside || busy || self.pinned || !self.visited {
            self.away_since = None;
            return false;
        }
        now - *self.away_since.get_or_insert(now) >= LINGER
    }

    /// Seconds until an abandoned toolbar closes.
    pub fn closes_in(&self, now: f64) -> Option<f64> {
        self.away_since.map(|t| (LINGER - (now - t)).max(0.0))
    }

    /// Whether to show the handle. `press` is where a held button went down:
    /// a drag on the remote screen must not run into the handle.
    pub fn handle_visible(
        &self,
        area: Rect,
        at: Pos2,
        bottom: bool,
        pointer: Option<Pos2>,
        press: Option<Pos2>,
    ) -> bool {
        if self.drag.is_some() {
            return true;
        }
        if let Some(p) = press {
            // Also when a quick drag has already left the edge.
            return Rect::from_center_size(at, HANDLE).contains(p);
        }
        pointer.is_some_and(|p| {
            area.contains(p) && if bottom { area.bottom() - p.y < NEAR } else { p.y - area.top() < NEAR }
        })
    }

    /// Move the toolbar along with a drag of the handle or the title. Returns
    /// true when the drag ends and the new place should be saved.
    pub fn dragged(&mut self, resp: &egui::Response, center_x: f32, area: Rect, s: &mut ToolbarSettings) -> bool {
        if resp.dragged()
            && let Some(p) = resp.interact_pointer_pos()
        {
            // The drag only counts as one after a few points of travel: measure from the press.
            let from = resp.ctx.input(|i| i.pointer.press_origin()).unwrap_or(p);
            let offset = *self.drag.get_or_insert(from.x - center_x);
            place(s, area, Pos2::new(p.x - offset, p.y));
        }
        resp.drag_stopped() && self.drag.take().is_some()
    }
}

fn place(s: &mut ToolbarSettings, area: Rect, p: Pos2) {
    s.x = ((p.x - area.left()) / area.width().max(1.0)).clamp(0.0, 1.0);
    s.bottom = p.y > area.center().y;
}

/// Center of the toolbar along the edge.
pub fn anchor_x(s: &ToolbarSettings, area: Rect) -> f32 {
    let x = if s.x.is_finite() { s.x.clamp(0.0, 1.0) } else { 0.5 };
    area.left() + area.width() * x
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    fn area() -> Rect {
        Rect::from_min_size(pos2(100.0, 40.0), vec2(1000.0, 800.0))
    }

    fn opened(by_pointer: bool) -> Toolbar {
        let mut t = Toolbar::default();
        t.show(by_pointer, true);
        t.rect = Some(Rect::from_min_size(pos2(400.0, 48.0), vec2(400.0, 30.0)));
        t
    }

    #[test]
    fn closes_after_the_pointer_leaves() {
        let (on, off) = (Some(pos2(500.0, 60.0)), Some(pos2(500.0, 400.0)));
        let mut t = opened(true);
        assert!(!t.should_close(on, false, 0.0));
        assert!(!t.should_close(off, false, 1.0));
        assert!(!t.should_close(on, false, 1.5), "coming back starts over");
        assert!(!t.should_close(off, false, 2.0));
        assert!(!t.should_close(off, true, 5.0), "an open menu holds it");
        assert!(!t.should_close(off, false, 6.0));
        assert!(t.should_close(off, false, 6.8));
        assert!(t.close(), "the session gets the keyboard back");
        assert!(!t.visible());
    }

    #[test]
    fn opened_by_keyboard_waits_for_the_pointer() {
        let off = Some(pos2(500.0, 400.0));
        let mut t = opened(false);
        assert!(!t.should_close(off, false, 0.0));
        assert!(!t.should_close(off, false, 60.0));
        assert!(!t.should_close(Some(pos2(500.0, 60.0)), false, 61.0));
        assert!(!t.should_close(off, false, 62.0));
        assert!(t.should_close(off, false, 63.0));
    }

    #[test]
    fn pinned_stays() {
        let mut t = opened(true);
        t.pinned = true;
        assert!(!t.should_close(None, false, 0.0));
        assert!(!t.should_close(None, false, 60.0));
    }

    #[test]
    fn handle_only_near_its_edge_and_not_during_a_remote_drag() {
        let t = Toolbar::default();
        let at = pos2(600.0, 46.0);
        let near = Some(pos2(200.0, 50.0));
        assert!(t.handle_visible(area(), at, false, near, None));
        assert!(!t.handle_visible(area(), at, true, near, None));
        assert!(!t.handle_visible(area(), at, false, Some(pos2(600.0, 300.0)), None));
        assert!(!t.handle_visible(area(), at, false, near, Some(pos2(600.0, 300.0))));
        assert!(t.handle_visible(area(), at, false, Some(at), Some(at)), "a press on the handle keeps it");
        assert!(t.handle_visible(area(), at, false, Some(pos2(300.0, 700.0)), Some(at)), "even far away");
    }

    #[test]
    fn placing() {
        let mut s = ToolbarSettings::default();
        assert_eq!(anchor_x(&s, area()), 600.0);
        place(&mut s, area(), pos2(350.0, 700.0));
        assert_eq!((s.x, s.bottom), (0.25, true));
        assert_eq!(anchor_x(&s, area()), 350.0);
        place(&mut s, area(), pos2(5000.0, 50.0));
        assert_eq!((s.x, s.bottom), (1.0, false));
        s.x = f32::NAN;
        assert_eq!(anchor_x(&s, area()), 600.0);
    }
}
