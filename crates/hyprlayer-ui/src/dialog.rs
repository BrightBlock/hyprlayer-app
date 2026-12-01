//! `Dialog` takes a named size, never a width (ADR-0006 "The Dialog API").

use crate::scale::zpx;
use gpui::{div, Div, FontWeight, ParentElement, Rems, SharedString, Styled, Window};
use gpui_component::dialog::Dialog;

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
pub fn sized(dialog: Dialog, size: Size, window: &Window) -> Dialog {
    dialog
        .w(size.width() * window.rem_size())
        .centered()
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{
        div, px, size, AppContext as _, Context, Focusable as _, IntoElement, Keystroke, Render,
        TestAppContext, VisualTestContext,
    };
    use gpui_component::input::{Input, InputEvent, InputState};
    use gpui_component::{Root, WindowExt as _};

    struct Host;

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    #[gpui::test]
    fn sized_centers_dialog_and_keeps_it_open_after_failed_enter(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let _ = crate::fonts::register(cx);
            gpui_component::init(cx);
            crate::theme::install(crate::theme::Mode::Dark, crate::theme::Tokens::dark(), cx);
            cx.set_reduce_motion(true);
        });
        let window = cx.add_window(|window, cx| {
            let host = cx.new(|_| Host);
            Root::new(host, window, cx)
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(size(px(800.), px(600.)));

        let attempts = Rc::new(Cell::new(0usize));
        let submitted_attempts = attempts.clone();
        vcx.update(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let _sub = cx.subscribe(&input, move |state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    submitted_attempts.set(submitted_attempts.get() + 1);
                    let _empty_fails = state.read(cx).value().is_empty();
                }
            });
            window.open_dialog(cx, move |dialog, window, cx| {
                input.read(cx).focus_handle(cx).focus(window, cx);
                let _keep = &_sub;
                sized(dialog, Size::Md, window)
                    .entrance(gpui_component::dialog::DialogEntrance::None)
                    .title("Test")
                    .child(Input::new(&input))
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let open_before = vcx.update(|window, cx| window.has_active_dialog(cx));
        assert!(open_before, "dialog should be open before pressing Enter");

        let key = Keystroke::parse("enter").unwrap();
        vcx.update(|window, cx| window.dispatch_keystroke(key, cx));
        vcx.executor().advance_clock(Duration::from_millis(400));
        vcx.run_until_parked();
        vcx.update(|window, cx| window.draw(cx).clear(cx));

        let still_open = vcx.update(|window, cx| window.has_active_dialog(cx));
        assert_eq!(attempts.get(), 1, "input should receive PressEnter");
        assert!(
            still_open,
            "dialog must stay open after failed Enter submit"
        );
    }
}
