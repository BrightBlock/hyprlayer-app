//! `Dialog` takes a named size, never a width (ADR-0006 "The Dialog API").

use crate::scale::zpx;
use gpui::{div, Div, FontWeight, ParentElement, Rems, SharedString, Styled, Window};
use gpui_component::dialog::{Dialog, DialogEntrance};

use crate::type_scale::{Type, Typed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Sm,
    Md,
    Lg,
    Xl,
    X2,
    X3,
    X4,
}

impl Size {
    /// Tailwind's `max-w-sm`…`max-w-4xl` at a 16px root.
    pub fn width(self) -> Rems {
        zpx(match self {
            Self::Sm => 384.0,
            Self::Md => 448.0,
            Self::Lg => 512.0,
            Self::Xl => 576.0,
            Self::X2 => 672.0,
            Self::X3 => 768.0,
            Self::X4 => 896.0,
        })
    }
}

/// `Dialog::w` takes `Pixels`, so the zoom is resolved here. Dialogs paint in Root's layer, outside
/// the shell's `text-body`, so they set it themselves. Centered to match Tauri `Dialog`, and
/// `on_ok` returns `false` so Enter inside an input never closes the dialog on its own.
/// Fade: `dialog-in` opens in place, where the default slides down from the window top.
pub fn sized(dialog: Dialog, size: Size, window: &Window) -> Dialog {
    dialog
        .w(size.width() * window.rem_size())
        .centered()
        .entrance(DialogEntrance::Fade)
        .on_ok(|_, _, _| false)
        .typed(Type::Body)
}

/// `Dialog`'s `text-body font-semibold` title; gpui-component's own is 16px.
pub fn title(text: impl Into<SharedString>) -> Div {
    div()
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}
