//! What stops drawing while the user is away: after [`AFTER`] without a key or pointer input the
//! hub's pulse rests and the text caret stays solid.

use std::time::{Duration, Instant};

use gpui::{
    App, DispatchPhase, Global, IntoElement, MouseDownEvent, MouseEvent, MouseMoveEvent,
    ScrollEvent, Styled as _, Task, Window, canvas,
};
use gpui_component::Theme;
use gpui_component::input::CursorBlink;

pub const AFTER: Duration = Duration::from_secs(10);

/// gpui-component's own idle timeout restarts only on an edit or a caret move, so the app's blink
/// policy is switched here instead.
struct Caret {
    last_input: Instant,
    /// Running while the caret blinks.
    rest: Option<Task<()>>,
}

impl Global for Caret {}

pub fn init(cx: &mut App) {
    cx.set_global(Caret {
        last_input: cx.background_executor().now(),
        rest: None,
    });
    cx.intercept_keystrokes(|_, window, cx| {
        if window.is_window_active() {
            wake_caret(cx);
        }
    })
    .detach();
    wake_caret(cx);
}

pub fn wake_caret(cx: &mut App) {
    let now = cx.background_executor().now();
    cx.global_mut::<Caret>().last_input = now;
    if cx.global::<Caret>().rest.is_none() {
        blink(CursorBlink::default(), cx);
        let rest = rest_when_idle(cx);
        cx.global_mut::<Caret>().rest = Some(rest);
    }
}

fn rest_when_idle(cx: &mut App) -> Task<()> {
    cx.spawn(async move |cx| {
        loop {
            let left = cx.update(|cx| {
                (cx.global::<Caret>().last_input + AFTER)
                    .saturating_duration_since(cx.background_executor().now())
            });
            if left.is_zero() {
                break cx.update(|cx| {
                    blink(CursorBlink::steady(), cx);
                    cx.global_mut::<Caret>().rest = None;
                });
            }
            cx.background_executor().timer(left).await;
        }
    })
}

/// Not `Theme::update`, which redraws every window: a focused caret watches the policy and redraws
/// only if it has to show itself.
fn blink(policy: CursorBlink, cx: &mut App) {
    Theme::global_mut(cx).cursor_blink = policy;
    Theme::sync_base(cx);
}

/// Wakes the caret on pointer input; the window's root paints it.
pub fn caret_watch() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, _| on_pointer(window, wake_caret),
    )
    .absolute()
    .size_0()
}

/// Calls `wake` on pointer input anywhere in the active window, even where something else takes
/// it. Call it while painting.
pub fn on_pointer(window: &mut Window, wake: impl Fn(&mut App) + Clone + 'static) {
    on::<MouseMoveEvent>(window, wake.clone());
    on::<MouseDownEvent>(window, wake.clone());
    on::<ScrollEvent>(window, wake);
}

fn on<E: MouseEvent>(window: &mut Window, wake: impl Fn(&mut App) + 'static) {
    window.on_mouse_event(move |_: &E, phase, window, cx| {
        if phase == DispatchPhase::Capture && window.is_window_active() {
            wake(cx);
        }
    });
}
