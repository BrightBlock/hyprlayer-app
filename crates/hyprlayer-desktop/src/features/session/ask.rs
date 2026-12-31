use gpui::{App, Global};

#[derive(Default)]
struct Wanted(Option<String>);

impl Global for Wanted {}

pub(crate) fn want(session: &str, cx: &mut App) {
    cx.default_global::<Wanted>().0 = Some(session.to_string());
}

pub(super) fn wanted(session: &str, cx: &App) -> bool {
    cx.try_global::<Wanted>()
        .is_some_and(|w| w.0.as_deref() == Some(session))
}

pub(super) fn settle(cx: &mut App) {
    cx.default_global::<Wanted>().0 = None;
}
