//! Text selection across transcript rows. Ways it could fail: rows join the copy out of order, a
//! drag keeps only the anchor row, shift-click stops at its own row, a middle row drops out, a
//! streamed row is replaced and loses its text, and a row scrolled out of view leaves the
//! selection or clears it.

use gpui::{
    div, point, px, AppContext as _, Bounds, ClipboardItem, Context, Entity,
    InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Pixels,
    Point, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    VisualTestContext, Window,
};
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_component::text::TextViewState;
use gpui_component::Root;

use super::{keep_breaks, plain, view, Store};
use crate::code;
use crate::theme::{self, Mode, Tokens};

const ROWS: usize = 60;
const COPY: &str = if cfg!(target_os = "macos") {
    "cmd-c"
} else {
    "ctrl-c"
};

fn row_text(ix: usize) -> String {
    match ix {
        1 => "row01 streams".into(),
        2 => code::fenced("rust", "fn row02() {}"),
        _ => format!("row{ix:02} says something"),
    }
}

enum Layout {
    /// gpui `list`, as the transcript's virtual list: only rows in view are painted.
    Virtual(Entity<MessageScrollerState>),
    /// Every row painted inside one scrolled container, like the web's 120-item tail.
    Mounted(ScrollHandle),
}

struct Transcript {
    store: Store,
    texts: Vec<String>,
    layout: Layout,
}

impl Render for Transcript {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.layout {
            Layout::Virtual(scroller) => {
                let this = cx.weak_entity();
                MessageScroller::new("transcript", scroller.clone(), move |ix, _, cx| {
                    this.update(cx, |t, cx| {
                        let state = t.store.sync(&format!("item-{ix}"), &t.texts[ix], cx);
                        view(&state, cx)
                    })
                    .expect("the transcript outlives its rows")
                })
                .into_any_element()
            }
            Layout::Mounted(handle) => {
                let handle = handle.clone();
                let rows = (0..ROWS)
                    .map(|ix| {
                        let state = self.store.sync(&format!("item-{ix}"), &self.texts[ix], cx);
                        div().px_3().pb_8().child(view(&state, cx))
                    })
                    .collect::<Vec<_>>();
                div()
                    .id("transcript")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .children(rows)
                    .into_any_element()
            }
        }
    }
}

fn setup(
    virtual_list: bool,
    cx: &mut TestAppContext,
) -> (Entity<Transcript>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(Mode::Dark, Tokens::dark(), cx);
    });
    let (root, cx) = cx.add_window_view(|window, cx| {
        let transcript = cx.new(|cx| Transcript {
            store: Store::default(),
            texts: (0..ROWS).map(row_text).collect(),
            layout: if virtual_list {
                Layout::Virtual(cx.new(|cx| MessageScrollerState::new(ROWS, cx)))
            } else {
                Layout::Mounted(ScrollHandle::new())
            },
        });
        Root::new(transcript, window, cx)
    });
    let transcript = root.read_with(cx, |root, _| {
        root.view().clone().downcast::<Transcript>().unwrap()
    });
    scroll_to(&transcript, 0, cx);
    (transcript, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

fn scroll_to(transcript: &Entity<Transcript>, ix: usize, cx: &mut VisualTestContext) {
    transcript.update(cx, |t, cx| match &t.layout {
        Layout::Virtual(scroller) => {
            scroller.update(cx, |s, cx| s.scroll_to_item(ix, cx));
        }
        Layout::Mounted(handle) => handle.scroll_to_top_of_item(ix),
    });
    draw(cx);
    draw(cx);
}

fn state(
    transcript: &Entity<Transcript>,
    ix: usize,
    cx: &mut VisualTestContext,
) -> Entity<TextViewState> {
    transcript.read_with(cx, |t, _| {
        t.store.get(&format!("item-{ix}")).unwrap().clone()
    })
}

fn bounds(
    transcript: &Entity<Transcript>,
    ix: usize,
    cx: &mut VisualTestContext,
) -> Bounds<Pixels> {
    let state = state(transcript, ix, cx);
    state.read_with(cx, |s, _| s.bounds())
}

fn start(b: Bounds<Pixels>) -> Point<Pixels> {
    b.origin + point(px(1.), px(4.))
}

/// Inside the row's last line, past its `rowNN` word: beside the text is blank space, which
/// shift-click does not extend to.
fn end(b: Bounds<Pixels>) -> Point<Pixels> {
    point(b.left() + px(100.), b.bottom() - px(4.))
}

fn drag(
    transcript: &Entity<Transcript>,
    from: usize,
    scroll: Option<usize>,
    to: usize,
    cx: &mut VisualTestContext,
) {
    let from = start(bounds(transcript, from, cx));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    draw(cx);
    if let Some(ix) = scroll {
        scroll_to(transcript, ix, cx);
    }
    let to = end(bounds(transcript, to, cx));
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    draw(cx);
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    draw(cx);
}

/// What the user's copy keystroke puts on the clipboard.
fn copied(cx: &mut VisualTestContext) -> String {
    cx.write_to_clipboard(ClipboardItem::new_string("nothing copied".into()));
    cx.simulate_keystrokes(COPY);
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default()
}

fn assert_rows(text: &str, rows: impl IntoIterator<Item = usize>) {
    let mut last = 0;
    for ix in rows {
        let at = text
            .find(&format!("row{ix:02}"))
            .unwrap_or_else(|| panic!("row{ix:02} missing from {text:?}"));
        assert!(at >= last, "row{ix:02} out of order in {text:?}");
        last = at;
    }
}

#[gpui::test]
fn drag_selects_across_three_rows_including_a_streamed_one(cx: &mut TestAppContext) {
    let (transcript, cx) = setup(true, cx);
    let streamed = state(&transcript, 1, cx);
    transcript.update(cx, |t, _| t.texts[1].push_str(" in place"));
    draw(cx);
    assert_eq!(
        state(&transcript, 1, cx),
        streamed,
        "a growing message keeps its state"
    );

    drag(&transcript, 0, None, 2, cx);

    let text = copied(cx);
    assert_rows(&text, 0..=2);
    assert!(
        text.contains("streams in place"),
        "the streamed tail is missing: {text:?}"
    );
    assert!(
        !text.contains("row03"),
        "the selection ran past its end: {text:?}"
    );
}

#[gpui::test]
fn shift_click_extends_across_three_rows(cx: &mut TestAppContext) {
    let (transcript, cx) = setup(true, cx);
    let (from, to) = (bounds(&transcript, 3, cx), bounds(&transcript, 5, cx));
    cx.simulate_click(start(from), Modifiers::default());
    draw(cx);
    cx.simulate_click(end(to), Modifiers::shift());
    draw(cx);

    let text = copied(cx);
    assert_rows(&text, 3..=5);
    assert!(
        !text.contains("row02") && !text.contains("row06"),
        "{text:?}"
    );
}

/// gpui `list` measures its overdraw but paints only the rows in view, and gpui-base drops a
/// TextView that stops painting from the window selection, so scrolling the anchor row away
/// clears it.
#[gpui::test]
#[ignore = "a virtual list's off-screen rows leave the window selection"]
fn virtual_list_keeps_a_row_scrolled_out_of_view(cx: &mut TestAppContext) {
    let (transcript, cx) = setup(true, cx);
    drag(&transcript, 0, Some(3), 6, cx);
    assert_rows(&copied(cx), 0..=6);
}

#[gpui::test]
fn mounted_rows_keep_a_row_scrolled_out_of_view(cx: &mut TestAppContext) {
    let (transcript, cx) = setup(false, cx);
    drag(&transcript, 0, Some(40), 42, cx);
    assert!(
        bounds(&transcript, 0, cx).bottom() < px(0.),
        "row00 is still in view"
    );
    let text = copied(cx);
    assert_rows(&text, 0..=42);
    assert!(
        !text.contains("row43"),
        "the selection ran past its end: {text:?}"
    );
}

#[test]
fn plain_text_ending_in_line_breaks_ends_without_a_hard_break() {
    for text in ["one\ntwo\n", "one\ntwo\r\n", "one\ntwo\n\n\n"] {
        assert_eq!(plain(text), "one\\\ntwo", "{text:?}");
    }
}

#[test]
fn keep_breaks_holds_a_fence_open_past_shorter_ones_inside_it() {
    assert_eq!(
        keep_breaks("````bash\n```\n~~~~\n````sh\nls\n````\ndone"),
        "````bash\n```\n~~~~\n````sh\nls\n````\ndone  "
    );
}

#[test]
fn keep_breaks_ends_prose_lines_and_leaves_blanks_and_fences() {
    assert_eq!(
        keep_breaks("## Title\nBash command\n\n```sh\nls  -a\n```\ndone"),
        "## Title  \nBash command  \n\n```sh\nls  -a\n```\ndone  "
    );
}
