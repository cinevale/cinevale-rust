//! A one-line text field: typing, the platform's input methods (composition for Japanese, Chinese, emoji pickers),
//! selection with the keyboard and the mouse, copy, cut and paste. Long text scrolls sideways to keep the cursor in
//! view. A secret field shows dots and never puts its text on the clipboard.
//!
//! The editing rules live in [`TextBuffer`]; this is the GPUI side: the input handler the platform talks to, the
//! key bindings, and the element that draws the text, the cursor and the selection.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, InteractiveElement, IntoElement,
    KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement, Pixels,
    Point, Render, ShapedLine, SharedString, Style, Styled, TextRun, UTF16Selection, Window, actions, div, fill, point,
    px, relative, size,
};

use crate::assets::FONT_FAMILY;
use crate::text_buffer::TextBuffer;
use crate::theme::{Theme, faded};

actions!(
    text_field,
    [
        /// Deletes the character before the caret (or the selection).
        Backspace,
        /// Deletes the character after the caret (or the selection).
        Delete,
        /// Moves the caret left.
        Left,
        /// Moves the caret right.
        Right,
        /// Extends the selection left.
        SelectLeft,
        /// Extends the selection right.
        SelectRight,
        /// Selects all the text (Edit ▸ Select All).
        SelectAll,
        /// Moves the caret to the start.
        Home,
        /// Moves the caret to the end.
        End,
        /// Selects to the start.
        SelectHome,
        /// Selects to the end.
        SelectEnd,
        /// Copies the selection (Edit ▸ Copy).
        Copy,
        /// Cuts the selection (Edit ▸ Cut).
        Cut,
        /// Pastes (Edit ▸ Paste).
        Paste,
        /// Enter: the field's owner acts on it.
        Submit,
        /// Opens the system's character palette (macOS).
        ShowCharacterPalette
    ]
);

/// The key context text fields bind their keys in.
const CONTEXT: &str = "TextField";

/// Binds the text field's keys. Called by [`crate::init`].
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// Every key binding of a text field.
fn bindings() -> Vec<KeyBinding> {
    let mut keys = vec![
        KeyBinding::new("backspace", Backspace, Some(CONTEXT)),
        KeyBinding::new("delete", Delete, Some(CONTEXT)),
        KeyBinding::new("left", Left, Some(CONTEXT)),
        KeyBinding::new("right", Right, Some(CONTEXT)),
        KeyBinding::new("shift-left", SelectLeft, Some(CONTEXT)),
        KeyBinding::new("shift-right", SelectRight, Some(CONTEXT)),
        KeyBinding::new("home", Home, Some(CONTEXT)),
        KeyBinding::new("end", End, Some(CONTEXT)),
        KeyBinding::new("shift-home", SelectHome, Some(CONTEXT)),
        KeyBinding::new("shift-end", SelectEnd, Some(CONTEXT)),
        KeyBinding::new("enter", Submit, Some(CONTEXT)),
    ];
    // Select all, copy, cut, paste: Cmd on macOS, Ctrl elsewhere. (GPUI's "secondary-" needs the system passed in,
    // which `KeyBinding::new` doesn't, so it would panic.)
    #[cfg(target_os = "macos")]
    keys.extend([
        KeyBinding::new("cmd-a", SelectAll, Some(CONTEXT)),
        KeyBinding::new("cmd-c", Copy, Some(CONTEXT)),
        KeyBinding::new("cmd-x", Cut, Some(CONTEXT)),
        KeyBinding::new("cmd-v", Paste, Some(CONTEXT)),
    ]);
    #[cfg(not(target_os = "macos"))]
    keys.extend([
        KeyBinding::new("ctrl-a", SelectAll, Some(CONTEXT)),
        KeyBinding::new("ctrl-c", Copy, Some(CONTEXT)),
        KeyBinding::new("ctrl-x", Cut, Some(CONTEXT)),
        KeyBinding::new("ctrl-v", Paste, Some(CONTEXT)),
    ]);
    // macOS's line-start and line-end keys, and its character palette.
    #[cfg(target_os = "macos")]
    keys.extend([
        KeyBinding::new("cmd-left", Home, Some(CONTEXT)),
        KeyBinding::new("cmd-right", End, Some(CONTEXT)),
        KeyBinding::new("cmd-shift-left", SelectHome, Some(CONTEXT)),
        KeyBinding::new("cmd-shift-right", SelectEnd, Some(CONTEXT)),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, Some(CONTEXT)),
    ]);
    keys
}

/// What copy or cut may put on the clipboard: the selection, never a secret's text (any program can read the
/// clipboard), and nothing when nothing is selected.
fn clipboard_text(buffer: &TextBuffer, secret: bool) -> Option<&str> {
    (!secret && !buffer.selection().is_empty()).then(|| buffer.selected_text())
}

/// What a text field tells its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextFieldEvent {
    /// The text changed.
    Changed(SharedString),
    /// The user pressed Enter.
    Submitted(SharedString),
}

/// A one-line text field.
pub struct TextField {
    buffer: TextBuffer,
    placeholder: SharedString,
    secret: bool,
    focus: FocusHandle,
    /// The last drawn line and its bounds, for mouse clicks and the input method's questions.
    last_line: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// How far the text is scrolled left to keep the cursor in view.
    scroll: Pixels,
    /// A mouse drag is selecting.
    dragging: bool,
}

impl EventEmitter<TextFieldEvent> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextField {
    /// An empty field showing `placeholder` until something is typed.
    #[must_use]
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            buffer: TextBuffer::default(),
            placeholder: placeholder.into(),
            secret: false,
            focus: cx.focus_handle(),
            last_line: None,
            last_bounds: None,
            scroll: px(0.),
            dragging: false,
        }
    }

    /// Shows dots instead of the text, and refuses copy and cut (for keys and passwords).
    #[must_use]
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    /// Holds at most `max_chars` characters.
    #[must_use]
    pub fn max_chars(mut self, max_chars: usize) -> Self {
        let text = self.buffer.text().to_owned();
        self.buffer = TextBuffer::new(&text, max_chars);
        self
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// Replaces the text (from the app, not the user: no [`TextFieldEvent::Changed`]).
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.buffer.set_text(text);
        cx.notify();
    }

    /// Replaces the text with all of it selected, so typing replaces it (a field holding a suggestion).
    pub fn set_text_selected(&mut self, text: &str, cx: &mut Context<Self>) {
        self.buffer.set_text(text);
        self.buffer.select_all();
        cx.notify();
    }

    fn edited(&mut self, before: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus);
        if before != self.buffer.text() {
            cx.emit(TextFieldEvent::Changed(self.buffer.text().to_owned().into()));
        }
        cx.notify();
    }

    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut TextBuffer)) {
        let before = self.buffer.text().to_owned();
        f(&mut self.buffer);
        self.edited(&before, window, cx);
    }

    fn movement(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut TextBuffer)) {
        f(&mut self.buffer);
        self.moved(window, cx);
    }

    fn backspace(&mut self, _: &Backspace, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, TextBuffer::backspace);
    }
    fn delete(&mut self, _: &Delete, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, TextBuffer::delete);
    }
    fn left(&mut self, _: &Left, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.left(false));
    }
    fn right(&mut self, _: &Right, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.right(false));
    }
    fn select_left(&mut self, _: &SelectLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.left(true));
    }
    fn select_right(&mut self, _: &SelectRight, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.right(true));
    }
    fn home(&mut self, _: &Home, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.home(false));
    }
    fn end(&mut self, _: &End, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.end(false));
    }
    fn select_home(&mut self, _: &SelectHome, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.home(true));
    }
    fn select_end(&mut self, _: &SelectEnd, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.end(true));
    }
    fn select_all(&mut self, _: &SelectAll, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, TextBuffer::select_all);
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = clipboard_text(&self.buffer, self.secret) {
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                ClipboardItem::new_string(text.to_owned()),
            );
        }
    }

    fn cut(&mut self, _: &Cut, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = clipboard_text(&self.buffer, self.secret) {
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                ClipboardItem::new_string(text.to_owned()),
            );
            self.edit(w, cx, |b| b.insert(""));
        }
    }

    fn paste(&mut self, _: &Paste, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx
            .read_clipboard(gpui::ClipboardKind::Standard)
            .and_then(|item| item.text())
        {
            self.edit(w, cx, |b| b.insert(&text));
        }
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextFieldEvent::Submitted(self.buffer.text().to_owned().into()));
    }

    // macOS only: elsewhere GPUI has no character palette (the call is deprecated there and does nothing).
    #[cfg(target_os = "macos")]
    #[allow(clippy::unused_self, reason = "GPUI action listeners take &mut self")]
    fn show_character_palette(&mut self, _: &ShowCharacterPalette, w: &mut Window, _: &mut Context<Self>) {
        w.show_character_palette();
    }

    /// The text offset under a window point, from the last drawn line.
    fn offset_at(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_line.as_ref()) else {
            return self.buffer.cursor();
        };
        if position.x < bounds.left() {
            return 0;
        }
        if position.x > bounds.right() {
            return self.buffer.text().len();
        }
        let display = line.closest_index_for_x(position.x - bounds.left() + self.scroll);
        self.buffer.from_display(display, self.secret)
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.dragging = true;
        let at = self.offset_at(ev.position);
        self.movement(window, cx, |b| b.move_to(at, ev.modifiers.shift));
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.dragging = false;
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dragging {
            let at = self.offset_at(ev.position);
            self.movement(window, cx, |b| b.move_to(at, true));
        }
    }

    fn text_runs(&self, len: usize, color: gpui::Hsla, window: &Window) -> Vec<TextRun> {
        let mut font = window.text_style().font();
        font.family = FONT_FAMILY.into();
        let base = TextRun {
            len,
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        // The composition is underlined, as every platform shows it.
        match self.buffer.marked() {
            Some(m) if !self.secret => {
                let underline = Some(gpui::UnderlineStyle {
                    color: Some(color),
                    thickness: px(1.),
                    wavy: false,
                });
                [(0, m.start, None), (m.start, m.end, underline), (m.end, len, None)]
                    .into_iter()
                    .filter(|(a, b, _)| b > a)
                    .map(|(a, b, u)| TextRun {
                        len: b - a,
                        underline: u,
                        ..base.clone()
                    })
                    .collect()
            }
            _ => vec![base],
        }
    }
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        // An input method may read the text around the cursor; a secret's text stays hidden.
        if self.secret {
            return None;
        }
        let (text, used) = self.buffer.text_for_utf16(&range);
        *actual = Some(used);
        Some(text)
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let (range, reversed) = self.buffer.selection_utf16();
        Some(UTF16Selection { range, reversed })
    }

    fn set_selected_text_range(&mut self, range: Range<usize>, w: &mut Window, cx: &mut Context<Self>) {
        self.movement(w, cx, |b| b.select_utf16(&range));
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.buffer.len_utf16())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.buffer.marked_utf16()
    }

    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.buffer.unmark();
        w.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit(w, cx, |b| b.replace_utf16(range.as_ref(), text));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit(w, cx, |b| b.compose_utf16(range.as_ref(), text, selected.as_ref()));
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Where the input method puts its candidate window: under the composed text.
        let line = self.last_line.as_ref()?;
        let start = self.buffer.to_display(self.buffer.from_utf16(range.start), self.secret);
        let end = self.buffer.to_display(self.buffer.from_utf16(range.end), self.secret);
        let x = |i: usize| bounds.left() + line.x_for_index(i.min(line.len())) - self.scroll;
        Some(Bounds::from_corners(
            point(x(start), bounds.top()),
            point(x(end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.last_bounds?;
        Some(self.buffer.to_utf16(self.offset_at(p)))
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let focused = self.focus.is_focused(window);
        let field = div()
            .id("text-field")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::submit))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move));
        #[cfg(target_os = "macos")]
        let field = field.on_action(cx.listener(Self::show_character_palette));
        field
            .h(t.button_height)
            .w_full()
            .px(px(14.))
            .flex()
            .items_center()
            .rounded(t.radius_tile)
            .bg(t.surface)
            .border_1()
            .border_color(if focused { t.highlight } else { t.divider })
            .font_family(FONT_FAMILY)
            .text_size(t.font_body)
            .text_color(t.text_primary)
            .child(TextElement { field: cx.entity() })
    }
}

/// Draws the field's text, selection and cursor, and hands the platform the input handler while painting.
struct TextElement {
    field: Entity<TextField>,
}

struct Prepainted {
    line: ShapedLine,
    selection: Option<PaintQuad>,
    cursor: Option<PaintQuad>,
    scroll: Pixels,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepainted {
        let t = *Theme::get(cx);
        let field = self.field.read(cx);
        let b = &field.buffer;
        let empty = b.text().is_empty();
        let (text, color): (SharedString, gpui::Hsla) = if empty {
            (field.placeholder.clone(), t.text_tertiary.into())
        } else {
            (b.display_text(field.secret).into(), t.text_primary.into())
        };
        let runs = if empty {
            let mut font = window.text_style().font();
            font.family = FONT_FAMILY.into();
            vec![TextRun {
                len: text.len(),
                font,
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }]
        } else {
            field.text_runs(text.len(), color, window)
        };
        let font_size = window.text_style().font_size.to_pixels(window.rem_size());
        let line = window.text_system().shape_line(text, font_size, &runs, None);

        let display = |o: usize| if empty { 0 } else { b.to_display(o, field.secret) };
        let cursor_x = line.x_for_index(display(b.cursor()));
        // Keep the cursor in view: scroll just enough, never past the text's start.
        let width = bounds.size.width - px(2.);
        let mut scroll = field.scroll;
        if cursor_x - scroll > width {
            scroll = cursor_x - width;
        }
        if cursor_x < scroll {
            scroll = cursor_x;
        }
        let at = |x: Pixels| bounds.left() + x - scroll;

        let sel = b.selection();
        let (selection, cursor) = if sel.is_empty() {
            let caret = fill(
                Bounds::new(point(at(cursor_x), bounds.top()), size(px(2.), bounds.size.height)),
                t.highlight,
            );
            (None, Some(caret))
        } else {
            let (x0, x1) = (line.x_for_index(display(sel.start)), line.x_for_index(display(sel.end)));
            let quad = fill(
                Bounds::from_corners(point(at(x0), bounds.top()), point(at(x1), bounds.bottom())),
                faded(t.highlight, 0.3),
            );
            (Some(quad), None)
        };
        Prepainted {
            line,
            selection,
            cursor,
            scroll,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        pre: &mut Prepainted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.field.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.field.clone()), cx);
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            if let Some(selection) = pre.selection.take() {
                window.paint_quad(selection);
            }
            let origin = point(bounds.left() - pre.scroll, bounds.top());
            if let Err(e) = pre
                .line
                .paint(origin, window.line_height(), gpui::TextAlign::Left, None, window, cx)
            {
                // A glyph that can't be drawn leaves a gap in this frame only; the next frame tries again.
                eprintln!("text field: couldn't draw the text: {e:#}");
            }
            if focus.is_focused(window)
                && let Some(cursor) = pre.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });
        let line = pre.line.clone();
        let scroll = pre.scroll;
        self.field.update(cx, |field, _| {
            field.last_line = Some(line);
            field.last_bounds = Some(bounds);
            field.scroll = scroll;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `KeyBinding::new` panics on a keystroke it can't read, which would take the app down at start.
    #[test]
    fn every_key_binding_parses() {
        assert!(bindings().len() >= 15);
    }

    #[test]
    fn a_secret_never_reaches_the_clipboard() {
        let mut b = TextBuffer::new("0123456789abcdef", 100);
        b.select_all();
        assert_eq!(clipboard_text(&b, true), None);
        assert_eq!(clipboard_text(&b, false), Some("0123456789abcdef"));
        b.end(false);
        assert_eq!(clipboard_text(&b, false), None);
    }
}
