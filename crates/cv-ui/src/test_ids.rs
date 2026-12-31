//! Where each element made with [`tracked_div`] is on screen, so the test hooks can click it by its id. Recorded as
//! each frame is drawn, only in `test-hooks` builds; a position counts only if it's from the latest frame, so a click
//! never lands where an element *was* (the C++ hooks' bug, `efeafd9`).

#[cfg(feature = "test-hooks")]
use gpui::{App, Bounds, Global, ParentElement as _, Pixels, Styled as _, canvas, px};
use gpui::{Div, ElementId, InteractiveElement as _, Stateful, div};

/// A `div` with `id`. In `test-hooks` builds it also records where it's drawn (the part not clipped away).
#[must_use]
pub fn tracked_div(id: impl Into<ElementId>) -> Stateful<Div> {
    let id = id.into();
    #[cfg(feature = "test-hooks")]
    {
        let name = id.to_string();
        div().id(id).relative().child(
            canvas(
                move |bounds, window, cx| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    if visible.size.width > px(0.) && visible.size.height > px(0.) {
                        cx.default_global::<Placed>().record(name, visible);
                    }
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
    }
    #[cfg(not(feature = "test-hooks"))]
    div().id(id)
}

/// Elements' positions, by id, with the frame each was drawn in.
#[cfg(feature = "test-hooks")]
#[derive(Default)]
struct Placed {
    frame: u64,
    at: std::collections::HashMap<String, (u64, Bounds<Pixels>)>,
}

#[cfg(feature = "test-hooks")]
impl Global for Placed {}

#[cfg(feature = "test-hooks")]
impl Placed {
    fn begin(&mut self) {
        self.frame += 1;
        // Keep the map from growing with ids that are gone for good.
        let frame = self.frame;
        self.at.retain(|_, (f, _)| *f + 1 >= frame);
    }

    fn record(&mut self, id: String, bounds: Bounds<Pixels>) {
        self.at.insert(id, (self.frame, bounds));
    }

    fn find(&self, id: &str) -> Option<Bounds<Pixels>> {
        self.at.get(id).filter(|(f, _)| *f == self.frame).map(|(_, b)| *b)
    }
}

/// A new frame starts: positions recorded before it no longer count. Called by the window's root as it renders.
#[cfg(feature = "test-hooks")]
pub fn begin_frame(cx: &mut App) {
    cx.default_global::<Placed>().begin();
}

/// Where the element `id` was in the latest frame, if it was on screen.
#[cfg(feature = "test-hooks")]
#[must_use]
pub fn find(cx: &App, id: &str) -> Option<Bounds<Pixels>> {
    cx.try_global::<Placed>()?.find(id)
}

/// Every element on screen in the latest frame, sorted.
#[cfg(feature = "test-hooks")]
#[must_use]
pub fn on_screen(cx: &App) -> Vec<String> {
    let Some(placed) = cx.try_global::<Placed>() else {
        return Vec::new();
    };
    let mut ids: Vec<String> = placed
        .at
        .iter()
        .filter(|(_, (f, _))| *f == placed.frame)
        .map(|(k, _)| k.clone())
        .collect();
    ids.sort();
    ids
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::Placed;

    #[test]
    fn only_the_latest_frame_counts() {
        let at = |x: f32| Bounds::new(point(px(x), px(0.)), size(px(10.), px(10.)));
        let mut placed = Placed::default();
        placed.begin();
        placed.record("button".into(), at(0.));
        assert_eq!(placed.find("button"), Some(at(0.)));
        // The next frame doesn't draw it (it moved off screen or its page closed): it's not there to click.
        placed.begin();
        assert_eq!(placed.find("button"), None);
        // Drawn again somewhere else: the new place, never the old.
        placed.begin();
        placed.record("button".into(), at(50.));
        assert_eq!(placed.find("button"), Some(at(50.)));
        // Ids gone for two frames are forgotten.
        placed.begin();
        placed.begin();
        assert!(placed.at.is_empty());
    }
}
