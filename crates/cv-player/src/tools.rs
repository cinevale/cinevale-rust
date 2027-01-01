//! The player's tool windows, each its own beside the player's (the picture stays in full view): the Equalizer
//! (Audio ▸ Equalizer…), Adjust Image (Video ▸ Adjust Image…) and the Playlist (View ▸ Show Playlist). Any of them
//! can be open at once. The core owns them (it opens, brings forward and closes them, and draws their content); each
//! window holds the core weakly, and opens where it was last (kept in the settings) while that's on a screen.

use cv_ui::Theme;
use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseMoveEvent, ParentElement, Pixels, Render, Size, Styled, Subscription, WeakEntity, Window, div, px, size,
};

use crate::core::PlayerCore;
use crate::tuner::TunerKind;

/// One of the tool windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Equalizer,
    Picture,
    Playlist,
}

impl Tool {
    /// Its place in the core's per-tool arrays.
    #[must_use]
    pub fn index(self) -> usize {
        match self {
            Tool::Equalizer => 0,
            Tool::Picture => 1,
            Tool::Playlist => 2,
        }
    }

    /// The sliders it shows, if it's one of the tuners.
    #[must_use]
    pub fn tuner(self) -> Option<TunerKind> {
        match self {
            Tool::Equalizer => Some(TunerKind::Equalizer),
            Tool::Picture => Some(TunerKind::Picture),
            Tool::Playlist => None,
        }
    }

    /// The tool showing `kind`'s sliders.
    #[must_use]
    pub fn of_tuner(kind: TunerKind) -> Tool {
        match kind {
            TunerKind::Equalizer => Tool::Equalizer,
            TunerKind::Picture => Tool::Picture,
        }
    }

    /// Its window's title.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Tool::Equalizer => "Equalizer",
            Tool::Picture => "Adjust Image",
            Tool::Playlist => "Playlist",
        }
    }

    /// Its size the first time: the equalizer tall enough for its eleven rows, the picture for its six.
    fn default_size(self) -> Size<Pixels> {
        match self {
            Tool::Equalizer => size(px(420.), px(840.)),
            Tool::Picture => size(px(420.), px(560.)),
            Tool::Playlist => size(px(380.), px(600.)),
        }
    }

    fn min_size(self) -> Size<Pixels> {
        match self {
            Tool::Equalizer | Tool::Picture => size(px(360.), px(400.)),
            Tool::Playlist => size(px(300.), px(240.)),
        }
    }
}

/// A window's frame as the settings keep it: `[x, y, width, height]` in screen points.
#[must_use]
pub fn place_of(bounds: Bounds<Pixels>) -> [f32; 4] {
    [
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    ]
}

/// Where `tool`'s window opens: at `kept` (the settings' place) if that's sane and on one of `screens`, at least as
/// big as the tool's smallest; else its first size in the middle of the main screen (`None`).
#[must_use]
pub fn opening_bounds(tool: Tool, kept: Option<[f32; 4]>, screens: &[Bounds<Pixels>]) -> Option<Bounds<Pixels>> {
    let [x, y, width, height] = kept.filter(crate::settings::place_is_sane)?;
    let min = tool.min_size();
    let bounds = Bounds {
        origin: gpui::point(px(x), px(y)),
        size: size(px(width).max(min.width), px(height).max(min.height)),
    };
    // A screen unplugged since: the window would open where nobody can see it.
    screens.iter().any(|s| s.intersects(&bounds)).then_some(bounds)
}

/// Opens `tool`'s window for `core`, telling the core once it's open (or couldn't open).
pub fn open(core: &WeakEntity<PlayerCore>, tool: Tool, kept: Option<[f32; 4]>, cx: &mut App) {
    let screens: Vec<Bounds<Pixels>> = cx.displays().iter().map(|d| d.bounds()).collect();
    let bounds =
        opening_bounds(tool, kept, &screens).unwrap_or_else(|| Bounds::centered(None, tool.default_size(), cx));
    let options = gpui::WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(tool.title().into()),
            ..Default::default()
        }),
        window_min_size: Some(tool.min_size()),
        ..gpui::WindowOptions::default()
    };
    let view_core = core.clone();
    let opening = cx.open_window(options, move |window, cx| {
        cx.new(|cx| ToolWindow::new(view_core, tool, window, cx))
    });
    // The player may have gone meanwhile (quitting): the window, if it opens, goes with the app.
    let _ = core.update(cx, |core, cx| {
        let task = cx.spawn(async move |this, cx| {
            let handle = match opening.await {
                Ok(handle) => Some(handle),
                Err(e) => {
                    log::warn!("player: the {} window didn't open: {e:#}", tool.title());
                    None
                }
            };
            if let Some(handle) = handle {
                let closed = this.clone();
                // Just opened: it's there to update.
                let _ = handle.update(cx, |_, window, cx| {
                    window.on_window_should_close(cx, move |window, cx| {
                        #[cfg(feature = "test-hooks")]
                        cv_ui::test_ids::forget_window(window.window_handle().window_id(), cx);
                        #[cfg(not(feature = "test-hooks"))]
                        let _ = window;
                        // The player may have gone first (quitting): nothing to tell it then.
                        let _ = closed.update(cx, |core, cx| core.tool_window_closed(tool, cx));
                        true
                    });
                });
            }
            // The core is alive: this task is its own, dropped with it.
            let _ = this.update(cx, |core, cx| core.tool_window_opened(tool, handle, cx));
        });
        core.keep_tool_opening(tool, task);
    });
}

/// A tool window's view: the core's content for its tool, with the drags, moves and Esc that happen in this window
/// passed to the core. It holds the core weakly (the core owns the window); with the core gone it shows nothing.
pub struct ToolWindow {
    core: WeakEntity<PlayerCore>,
    tool: Tool,
    focus: FocusHandle,
    _changed: Option<Subscription>,
    _moved: Subscription,
}

impl ToolWindow {
    /// The view of `core`'s `tool`; redrawn when the core changes, its frame told to the core when it moves.
    pub fn new(core: WeakEntity<PlayerCore>, tool: Tool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let changed = core.upgrade().map(|core| cx.observe(&core, |_, _, cx| cx.notify()));
        let moved = cx.observe_window_bounds(window, move |this, window, cx| {
            let bounds = window.window_bounds().get_bounds();
            // A core that's gone (the player closing) has nowhere to keep it.
            let _ = this.core.update(cx, |core, cx| core.tool_moved(tool, bounds, cx));
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            core,
            tool,
            focus,
            _changed: changed,
            _moved: moved,
        }
    }
}

impl Render for ToolWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "test-hooks")]
        cv_ui::test_ids::begin_frame(window, cx);
        #[cfg(not(feature = "test-hooks"))]
        let _ = window;
        let tool = self.tool;
        let content = self
            .core
            .update(cx, |core, cx| core.tool_panel(tool, cx))
            .ok()
            .flatten();
        // Each passes its event to the core; a core that's gone (the player closing) has nothing to do with it, so
        // the updates' failures below are dropped on purpose.
        let (moved, released, escape) = (self.core.clone(), self.core.clone(), self.core.clone());
        let released_out = self.core.clone();
        div()
            .track_focus(&self.focus)
            .size_full()
            .bg(Theme::get(cx).page)
            .on_mouse_move(move |e: &MouseMoveEvent, _, cx: &mut App| {
                let _ = moved.update(cx, |core, cx| core.tuner_pointer_moved(e, cx));
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx: &mut App| {
                let _ = released.update(cx, PlayerCore::tuner_released);
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx: &mut App| {
                let _ = released_out.update(cx, PlayerCore::tuner_released);
            })
            .on_key_down(move |e: &KeyDownEvent, _, cx: &mut App| {
                if e.keystroke.key == "escape" {
                    let _ = escape.update(cx, |core, cx| core.close_tool(tool, cx));
                }
            })
            .children(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: gpui::point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    #[test]
    fn a_window_opens_where_it_was_while_that_is_on_a_screen() {
        let screens = [screen(0., 0., 1728., 1117.), screen(1728., 0., 2560., 1440.)];
        // Kept on the second screen: there.
        let kept = Some([2000., 100., 400., 700.]);
        assert_eq!(
            opening_bounds(Tool::Equalizer, kept, &screens),
            Some(screen(2000., 100., 400., 700.))
        );
        // That screen unplugged: the default place.
        assert_eq!(opening_bounds(Tool::Equalizer, kept, &screens[..1]), None);
        // Nothing kept, or nonsense kept: the default place.
        assert_eq!(opening_bounds(Tool::Playlist, None, &screens), None);
        for bad in [
            [f32::NAN, 0., 400., 400.],
            [0., 0., -5., 400.],
            [0., 0., 400., 1e9],
            [1e9, 0., 400., 400.],
        ] {
            assert_eq!(opening_bounds(Tool::Playlist, Some(bad), &screens), None, "{bad:?}");
        }
        // Smaller than the tool allows: grown to its smallest.
        let small = opening_bounds(Tool::Picture, Some([10., 10., 120., 120.]), &screens).expect("on screen");
        assert_eq!(small.size, Tool::Picture.min_size());
        assert_eq!(place_of(screen(1., 2., 3., 4.)), [1., 2., 3., 4.]);
    }
}
