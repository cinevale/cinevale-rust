//! Where each element made with [`tracked_div`] is on screen, so the test hooks can click it by its id. Recorded as
//! each frame is drawn, only in `test-hooks` builds, per window (the player's panels may have windows of their own);
//! a position counts only if it's from its window's latest frame, so a click never lands where an element *was* (the
//! C++ hooks' bug, `efeafd9`).

#[cfg(feature = "test-hooks")]
use gpui::{App, Bounds, Global, ParentElement as _, Pixels, Styled as _, Window, WindowId, canvas, px};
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
                        let drawn_in = window.window_handle().window_id();
                        cx.default_global::<Placed>().record(drawn_in, name, visible);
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

/// Elements' positions, by window and id, with the frame of that window each was drawn in.
#[cfg(feature = "test-hooks")]
#[derive(Default)]
struct Placed {
    windows: std::collections::HashMap<WindowId, Drawn>,
}

#[cfg(feature = "test-hooks")]
#[derive(Default)]
struct Drawn {
    frame: u64,
    at: std::collections::HashMap<String, (u64, Bounds<Pixels>)>,
}

#[cfg(feature = "test-hooks")]
impl Global for Placed {}

#[cfg(feature = "test-hooks")]
impl Placed {
    fn begin(&mut self, window: WindowId) {
        let drawn = self.windows.entry(window).or_default();
        drawn.frame += 1;
        // Keep the map from growing with ids that are gone for good.
        let frame = drawn.frame;
        drawn.at.retain(|_, (f, _)| *f + 1 >= frame);
    }

    fn record(&mut self, window: WindowId, id: String, bounds: Bounds<Pixels>) {
        let drawn = self.windows.entry(window).or_default();
        let frame = drawn.frame;
        drawn.at.insert(id, (frame, bounds));
    }

    fn find(&self, id: &str) -> Option<(WindowId, Bounds<Pixels>)> {
        self.windows.iter().find_map(|(window, drawn)| {
            drawn
                .at
                .get(id)
                .filter(|(f, _)| *f == drawn.frame)
                .map(|(_, b)| (*window, *b))
        })
    }

    fn forget(&mut self, window: WindowId) {
        self.windows.remove(&window);
    }
}

/// A new frame of `window` starts: positions it recorded before no longer count. Called by each window's root as it
/// renders.
#[cfg(feature = "test-hooks")]
pub fn begin_frame(window: &Window, cx: &mut App) {
    cx.default_global::<Placed>().begin(window.window_handle().window_id());
}

/// A window closed: nothing in it can be clicked any more.
#[cfg(feature = "test-hooks")]
pub fn forget_window(window: WindowId, cx: &mut App) {
    cx.default_global::<Placed>().forget(window);
}

/// Where the element `id` was in its window's latest frame, and which window, if it was on screen.
#[cfg(feature = "test-hooks")]
#[must_use]
pub fn find(cx: &App, id: &str) -> Option<(WindowId, Bounds<Pixels>)> {
    cx.try_global::<Placed>()?.find(id)
}

/// Every element on screen in its window's latest frame, sorted.
#[cfg(feature = "test-hooks")]
#[must_use]
pub fn on_screen(cx: &App) -> Vec<String> {
    let Some(placed) = cx.try_global::<Placed>() else {
        return Vec::new();
    };
    let mut ids: Vec<String> = placed
        .windows
        .values()
        .flat_map(|drawn| {
            drawn
                .at
                .iter()
                .filter(|(_, (f, _))| *f == drawn.frame)
                .map(|(k, _)| k.clone())
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests {
    use gpui::{Bounds, WindowId, point, px, size};

    use super::Placed;

    #[test]
    fn only_the_latest_frame_of_each_window_counts() {
        let at = |x: f32| Bounds::new(point(px(x), px(0.)), size(px(10.), px(10.)));
        let (main, panel) = (WindowId::from(1), WindowId::from(2));
        let mut placed = Placed::default();
        placed.begin(main);
        placed.record(main, "button".into(), at(0.));
        assert_eq!(placed.find("button"), Some((main, at(0.))));
        // The next frame doesn't draw it (it moved off screen or its page closed): it's not there to click.
        placed.begin(main);
        assert_eq!(placed.find("button"), None);
        // Drawn again somewhere else: the new place, never the old.
        placed.begin(main);
        placed.record(main, "button".into(), at(50.));
        assert_eq!(placed.find("button"), Some((main, at(50.))));
        // Another window's frames don't make the main window's positions stale, and its own are found there.
        placed.begin(panel);
        placed.record(panel, "slider".into(), at(5.));
        placed.begin(panel);
        placed.record(panel, "slider".into(), at(6.));
        assert_eq!(placed.find("button"), Some((main, at(50.))));
        assert_eq!(placed.find("slider"), Some((panel, at(6.))));
        // Ids gone for two frames are forgotten; a closed window's all at once.
        placed.begin(main);
        placed.begin(main);
        assert!(placed.windows[&main].at.is_empty());
        placed.forget(panel);
        assert_eq!(placed.find("slider"), None);
    }
}
