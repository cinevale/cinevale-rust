//! Cinevale's look: the [`Theme`], the font and icons, and the components every screen is built from (buttons, icon
//! buttons, text fields, dialogs, toasts). Screens never write a colour or a size themselves.
//!
//! Call [`init`] once at start, and give GPUI [`Assets`] (`Application::with_assets`) so icons load.

mod assets;
mod button;
mod dialog;
pub mod test_ids;
mod text_buffer;
mod text_field;
mod theme;
mod toast;
mod tooltip;

pub use assets::{Assets, FONT_FAMILY, Icon, LOGO_PATH, register_fonts};
pub use button::{
    ButtonKind, IconButtonSize, bar_button, bar_button_showing, button, disc_button, icon, icon_button, logo,
    player_button, progress_bar, switch, text_bar_button,
};
pub use dialog::{CloseReason, Dialog, DialogEvent, DialogState};
pub use test_ids::tracked_div;
pub use text_buffer::{DEFAULT_MAX_CHARS, SECRET_DOT, TextBuffer};
pub use text_field::{TextField, TextFieldEvent};

/// The text field's editing actions, for the Edit menu.
pub mod edit {
    pub use crate::text_field::{Copy, Cut, Paste, SelectAll};
}
pub use theme::{Theme, faded};
pub use toast::{MAX_WAITING, Toast, ToastQueue, ToastRun, Toasts};
pub use tooltip::Tooltip;

/// Sets up the look for the whole app: the theme and the font.
///
/// # Errors
/// When the font can't be registered (the app still works, in the system font).
pub fn init(cx: &mut gpui::App) -> gpui::Result<()> {
    cx.set_global(Theme::DARK);
    text_field::bind_keys(cx);
    register_fonts(cx)
}
