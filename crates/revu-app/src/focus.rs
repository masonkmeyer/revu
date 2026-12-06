//! Keyboard focus: which controls Tab visits, how the focused one is shown, and keeping it on screen.
//!
//! Every control the keyboard can use is built with [`tab`] (or [`field`], for text areas)
//! instead of a bare `div().id(..)`. That wrapper does four jobs a plain div can't:
//!
//! * gives the control a stable focus handle, which is what makes it a tab stop at all;
//! * draws a ring around it when focus arrived by keyboard (not after every mouse click);
//! * scrolls it into view when Tab lands on it inside a scrolled area;
//! * hides it from Tab while a modal is up, so focus can't wander behind the dialog.
//!
//! What a control needs to know (is a modal open? did focus come from the keyboard? what
//! scrolls here?) is gathered once per frame by [`begin_frame`] and [`region`] and read when the
//! control is *built*, so controls don't each need that threaded through their arguments.

use crate::theme;
use gpui::{
    App, Bounds, Div, ElementId, FocusHandle, IntoElement, ParentElement, Pixels, Point, RenderOnce,
    ScrollHandle, Stateful, Styled, Window, canvas, div, prelude::*,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Where a control lives, which decides whether Tab can reach it right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// The review itself: the header, file tree, diff. Out of reach while a modal is open.
    Page,
    /// A dialog (or the comment composer), which owns the keyboard until it closes.
    Modal,
}

/// What scrolls to reveal a focused control.
#[derive(Clone)]
pub enum Scroller {
    /// It never scrolls out of view.
    Fixed,
    /// The virtualized diff list.
    List,
    /// A scrolled container we hold the handle of.
    Handle(ScrollHandle),
}

/// Everything a control reads about the frame it is built in.
#[derive(Clone)]
struct Frame {
    /// A modal is open: page controls are not tab stops.
    inert: bool,
    /// Focus got here from the keyboard, so show the ring.
    keyboard: bool,
    /// Scroll the focused control into view, once. Shared by every control built this frame.
    reveal: Rc<Cell<bool>>,
    scope: Scope,
    scroller: Scroller,
    claim: Option<Rc<Claim>>,
}

thread_local! {
    static FRAME: RefCell<Frame> = RefCell::new(Frame {
        inert: false,
        keyboard: false,
        reveal: Rc::new(Cell::new(false)),
        scope: Scope::Page,
        scroller: Scroller::Fixed,
        claim: None,
    });
    /// The diff-list controls drawn in the latest frame.
    static LIST_STOPS: RefCell<Vec<FocusHandle>> = const { RefCell::new(Vec::new()) };
}

/// Start a frame. Call before building anything that contains controls.
pub fn begin_frame(inert: bool, keyboard: bool, reveal: bool, claim: Option<Rc<Claim>>) {
    LIST_STOPS.with(|s| s.borrow_mut().clear());
    FRAME.with(|f| {
        *f.borrow_mut() = Frame {
            inert,
            keyboard,
            reveal: Rc::new(Cell::new(reveal)),
            scope: Scope::Page,
            scroller: Scroller::Fixed,
            claim,
        };
    });
}

/// Whether `id` was a control in the diff list when it was last drawn.
pub fn in_list(handle: &FocusHandle) -> bool {
    LIST_STOPS.with(|s| s.borrow().contains(handle))
}

/// The diff list only draws the controls of rows on screen, so Tab can't reach the next hunk's
/// arrows until the list has scrolled to them. When Tab runs off the end of what's drawn, the
/// list scrolls a page and a `Claim` takes the first (or, going back, the last) control that
/// appears, skipping the one focus is leaving.
pub struct Claim {
    back: bool,
    from: FocusHandle,
    seen: Cell<bool>,
    found: Cell<bool>,
}

impl Claim {
    pub fn new(back: bool, from: FocusHandle) -> Rc<Self> {
        Rc::new(Self { back, from, seen: Cell::new(false), found: Cell::new(false) })
    }
    pub fn back(&self) -> bool {
        self.back
    }
    /// Whether any frame has been drawn with this claim yet.
    pub fn seen(&self) -> bool {
        self.seen.get()
    }
    pub fn mark_seen(&self) {
        self.seen.set(true);
    }
    /// A control took the claim.
    pub fn found(&self) -> bool {
        self.found.get()
    }
}

/// Controls built while this is alive belong to `scope` and scroll with `scroller`.
pub fn region(scope: Scope, scroller: Scroller) -> Region {
    let previous = FRAME.with(|f| {
        let mut f = f.borrow_mut();
        (std::mem::replace(&mut f.scope, scope), std::mem::replace(&mut f.scroller, scroller))
    });
    Region(Some(previous))
}

pub struct Region(Option<(Scope, Scroller)>);

impl Drop for Region {
    fn drop(&mut self) {
        if let Some((scope, scroller)) = self.0.take() {
            FRAME.with(|f| {
                let mut f = f.borrow_mut();
                f.scope = scope;
                f.scroller = scroller;
            });
        }
    }
}

/// A control Tab can reach. Build it with [`tab`]; it is a tab stop that Enter and Space activate
/// (through the `on_click` the style closure attached).
#[derive(IntoElement)]
pub struct Tab {
    id: ElementId,
    inner: Stateful<Div>,
    /// A text area brings its own handle (the app routes typing by it) and is outlined whenever it
    /// has focus, mouse or keyboard, since that is what tells you where typing will land.
    handle: Option<FocusHandle>,
    frame: Frame,
}

/// A button, row or chip: `style` receives a fresh `div().id(id)` to dress and wire up.
pub fn tab(id: impl Into<ElementId>, style: impl FnOnce(Stateful<Div>) -> Stateful<Div>) -> Tab {
    let id = id.into();
    let inner = style(div().id(id.clone()));
    Tab { id, inner, handle: None, frame: FRAME.with(|f| f.borrow().clone()) }
}

/// A text area that `handle` tracks.
pub fn field(id: impl Into<ElementId>, handle: &FocusHandle, style: impl FnOnce(Stateful<Div>) -> Stateful<Div>) -> Tab {
    let id = id.into();
    let inner = style(div().id(id.clone()));
    Tab { id, inner, handle: Some(handle.clone()), frame: FRAME.with(|f| f.borrow().clone()) }
}

impl RenderOnce for Tab {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Tab { id, inner, handle, frame } = self;
        let field = handle.is_some();
        if !(frame.scope == Scope::Modal || !frame.inert) {
            return inner.into_any_element();
        }
        #[cfg(test)]
        let path = window.with_global_id(id.clone(), |global_id, _| {
            global_id.iter().map(|part| format!("{part:?}")).collect::<Vec<_>>().join("/")
        });
        // The handle lives as long as the control keeps being drawn, so focus survives re-renders.
        let handle = handle.unwrap_or_else(|| {
            window.with_global_id(id, |global_id, window| {
                window.with_element_state(global_id, |state: Option<FocusHandle>, _| {
                    let handle = state.unwrap_or_else(|| cx.focus_handle().tab_stop(true));
                    (handle.clone(), handle)
                })
            })
        });
        #[cfg(test)]
        seen::record(&handle, path);
        if frame.scope == Scope::Page && matches!(frame.scroller, Scroller::List) {
            LIST_STOPS.with(|s| s.borrow_mut().push(handle.clone()));
            if let Some(claim) = frame.claim.as_ref().filter(|c| handle != c.from && (c.back || !c.found())) {
                // Going back, the last control drawn wins, so keep taking it.
                window.focus(&handle);
                claim.found.set(true);
            }
        }
        let focused = handle.is_focused(window);
        let mut el = inner.track_focus(&handle);
        if focused && (field || frame.keyboard) {
            el = el.border_color(theme::accent());
            if !field {
                el = el.bg(theme::accent().opacity(0.16));
            }
        }
        if focused && frame.reveal.get() {
            let (reveal, scroller) = (frame.reveal.clone(), frame.scroller.clone());
            // A transparent layer exactly over the control, to learn where it landed this frame.
            el = el.relative().child(
                canvas(
                    move |bounds, window, _| {
                        if reveal.replace(false) {
                            scroll_into_view(bounds, &scroller, window);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        }
        el.into_any_element()
    }
}

/// How far to move content so `target` sits inside `view` (0 if it already does, or can't fit).
fn nudge(target_top: Pixels, target_bottom: Pixels, view_top: Pixels, view_bottom: Pixels) -> Pixels {
    if target_bottom - target_top > view_bottom - view_top {
        Pixels::ZERO
    } else if target_top < view_top {
        view_top - target_top
    } else if target_bottom > view_bottom {
        view_bottom - target_bottom
    } else {
        Pixels::ZERO
    }
}

fn scroll_into_view(bounds: Bounds<Pixels>, scroller: &Scroller, window: &mut Window) {
    match scroller {
        Scroller::Fixed => {}
        // The list watches for this while it lays out its rows and scrolls to match.
        Scroller::List => window.request_autoscroll(bounds),
        Scroller::Handle(handle) => {
            let view = handle.bounds();
            let (max, offset) = (handle.max_offset(), handle.offset());
            let dy = nudge(bounds.top(), bounds.bottom(), view.top(), view.bottom());
            let dx = nudge(bounds.left(), bounds.right(), view.left(), view.right());
            let clamp = |v: Pixels, max: Pixels| v.max(-max).min(Pixels::ZERO);
            let next = Point::new(clamp(offset.x + dx, max.width), clamp(offset.y + dy, max.height));
            if next != offset {
                handle.set_offset(next);
                // Moving the content mid-frame leaves this frame stale; draw one more.
                window.on_next_frame(|window, _| window.refresh());
            }
        }
    }
}

/// Tests want to say "focus is on the Cancel button in the comment box", but a focus handle is an
/// opaque number. Every control drawn records where it is, so a test can look that up.
#[cfg(test)]
pub(crate) mod seen {
    use super::*;

    thread_local! {
        static SEEN: RefCell<Vec<(FocusHandle, String)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn record(handle: &FocusHandle, path: String) {
        SEEN.with(|seen| {
            let mut seen = seen.borrow_mut();
            match seen.iter_mut().find(|(h, _)| h == handle) {
                Some(entry) => entry.1 = path,
                None => seen.push((handle.clone(), path)),
            }
        });
    }

    /// The element path (`Name("settings-box")/Name("reset-ignore")`...) of the focused control.
    pub fn focused_path(window: &Window, cx: &App) -> Option<String> {
        let focused = window.focused(cx)?;
        SEEN.with(|seen| seen.borrow().iter().find(|(h, _)| *h == focused).map(|(_, path)| path.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudges_only_as_far_as_needed() {
        let px = Pixels::from;
        // Already inside: stay.
        assert_eq!(nudge(px(20.), px(40.), px(0.), px(100.)), px(0.));
        // Below the bottom edge: content moves up (negative) just far enough.
        assert_eq!(nudge(px(90.), px(130.), px(0.), px(100.)), px(-30.));
        // Above the top edge: content moves down.
        assert_eq!(nudge(px(-25.), px(-5.), px(0.), px(100.)), px(25.));
        // Taller than the view: don't thrash.
        assert_eq!(nudge(px(-10.), px(500.), px(0.), px(100.)), px(0.));
    }
}
