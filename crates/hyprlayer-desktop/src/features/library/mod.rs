//! The Library page (G11a), New thought (`CreateDocDialog`) and the `doc` tab (`DocPreviewTab`).
//! A thoughts doc's body edits in the shared text editor, saved with its frontmatter untouched.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, fill, point, size, AnyElement, AnyView, App, AppContext as _, Bounds, Context,
    Corners, Entity, FontWeight, InteractiveElement as _, IntoElement, List, ListState,
    ParentElement as _, Pixels, Point, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::docs::frontmatter::FmPatch;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::runtime::library::{Document, FrontmatterEdit};
use hyprlayer_core::store::ProjectSource;
use hyprlayer_models::DocStateChange;
use hyprlayer_ui::editor::Look;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::Value;

use crate::error::UiError;
use crate::features::files::editor::{Base, Head, Source, TextEditor};
use crate::navigation::{Navigation, Route};
use crate::query::{Fetched, Query};
use crate::tabs::kinds;

mod blank;
mod card;
mod create;
mod detail;
mod draft;
mod list;
pub(crate) mod model;
mod nav;
mod outline;
mod page;
mod properties;
mod rail;
mod related;
mod sync;
mod tab;

use create::CreateDoc;
pub(crate) use list::status_pill;
pub use page::{Breadcrumb, LibraryPage};
pub use sync::ThoughtsSync;
use tab::DocPreviewTab;

use model::Search;

pub use crate::tabs::tree::DOC;

/// `useDocWebUrl`'s read for the open doc, with the shell's watch on it.
type WebUrl = (Entity<Query<String, Option<String>>>, gpui::Subscription);

/// Each popover anchor's bounds from the last frame, recorded at prepaint.
pub(crate) type Anchors = Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>;

/// `border`: the anchor's border width, since an absolute child fills only the padding box.
pub(crate) fn probe(anchors: &Anchors, key: &'static str, border: f32) -> impl IntoElement {
    let anchors = anchors.clone();
    canvas(
        move |bounds, _, _| {
            anchors.borrow_mut().insert(key, bounds);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset(zpx(-border))
}

/// Below the anchor by `Popover`'s 4px gap, at its left edge or, for `end`, its right.
pub(crate) fn anchor_point(anchors: &Anchors, key: &str, end: bool) -> Option<Point<Pixels>> {
    let b = *anchors.borrow().get(key)?;
    let x = if end { b.right() } else { b.left() };
    Some(point(x, b.bottom() + gpui::px(4.0)))
}

fn scrollbar_overlay(
    metrics: impl Fn() -> (Pixels, Pixels, Pixels) + 'static,
    shown: bool,
    report: impl Fn(bool, &mut App) + 'static,
    color: gpui::Hsla,
) -> impl IntoElement {
    let metrics = Rc::new(metrics);
    let paint_metrics = metrics.clone();
    canvas(
        move |_, _, cx| {
            let (max, _, _) = metrics();
            let over = max > gpui::px(0.5);
            if over != shown {
                cx.defer(move |cx| report(over, cx));
            }
        },
        move |bounds, (), window, _| {
            let (max, offset, view) = paint_metrics();
            if !(shown && max > gpui::px(0.0) && view > gpui::px(0.0)) {
                return;
            }
            let rem = window.rem_size();
            let track_w = zpx(8.0).to_pixels(rem);
            let pad = zpx(2.0).to_pixels(rem);
            let length = view * (view / (view + max));
            let top = (view - length) * (-offset / max).clamp(0.0, 1.0);
            let thumb = Bounds::new(
                point(bounds.right() - track_w + pad, bounds.top() + top + pad),
                size(
                    (track_w - pad * 2.0).max(gpui::px(1.0)),
                    (length - pad * 2.0).max(gpui::px(4.0)),
                ),
            );
            let radius = thumb.size.width / 2.0;
            window.paint_quad(fill(thumb, color).corner_radii(Corners::all(radius)));
        },
    )
    .absolute()
    .inset_0()
}

/// WebKit's 8px scrollbar (`index.css`), which takes layout width while its content overflows:
/// `content` (an `overflow_y_scroll` tracking `handle`) gives up its right 8px to the thumb.
/// The thumb reads `handle` during paint, so scrolling needs no entity re-render.
/// `shown` is what the last frame measured; `report` hears when that changes.
pub(crate) fn scroll_area(
    content: gpui::Stateful<gpui::Div>,
    handle: &ScrollHandle,
    shown: bool,
    report: impl Fn(bool, &mut App) + 'static,
    t: hyprlayer_ui::theme::Tokens,
) -> gpui::Div {
    let probe = handle.clone();
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(content.flex_1().min_h_0().when(shown, |c| c.mr(zpx(8.0))))
        .child(scrollbar_overlay(
            move || {
                (
                    probe.max_offset().y,
                    probe.offset().y,
                    probe.bounds().size.height,
                )
            },
            shown,
            report,
            t.panel_2,
        ))
}

/// `scroll_area` for a virtualized `gpui::List`.
pub(crate) fn list_scroll_area(
    content: List,
    state: &ListState,
    shown: bool,
    report: impl Fn(bool, &mut App) + 'static,
    t: hyprlayer_ui::theme::Tokens,
) -> gpui::Div {
    let probe = state.clone();
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(content.flex_1().min_h_0().when(shown, |c| c.mr(zpx(8.0))))
        .child(scrollbar_overlay(
            move || {
                (
                    probe.max_offset_for_scrollbar().y,
                    probe.scroll_px_offset_for_scrollbar().y,
                    probe.viewport_bounds().size.height,
                )
            },
            shown,
            report,
            t.panel_2,
        ))
}

/// `RowSpine`.
pub(crate) fn spine(t: hyprlayer_ui::theme::Tokens) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .w(zpx(3.0))
        .bg(t.accent)
}

/// The title bar's crumb on the Library: `‹ project › Library › <box> › <doc>`.
pub fn breadcrumb(nav: &Navigation, cx: &App) -> Option<Breadcrumb> {
    let projects = nav.projects(cx).map(<[_]>::to_vec).unwrap_or_default();
    nav.library
        .page
        .as_ref()
        .filter(|_| nav.route == Route::Library)
        .map(|page| page.read(cx).breadcrumb(&projects, cx))
}

/// The doc open on the Library, for its title-bar actions.
fn open_doc(
    nav: &Navigation,
    cx: &App,
) -> Option<(Entity<LibraryPage>, Entity<detail::DocDetail>)> {
    let page = nav
        .library
        .page
        .as_ref()
        .filter(|_| nav.route == Route::Library)?;
    let detail = page.read(cx).shown()?.clone();
    Some((page.clone(), detail))
}

/// The title bar's leading Library actions: "View on GitHub" while the open doc has a web URL,
/// then `LibrarySyncButton` while its repo syncs through git.
pub fn title_actions(nav: &Navigation, cx: &App) -> Option<AnyElement> {
    let page = nav
        .library
        .page
        .as_ref()
        .filter(|_| nav.route == Route::Library)?;
    let t = tokens(cx);
    let web = open_doc(nav, cx)
        .and_then(|(_, detail)| detail.read(cx).web_url(cx).map(str::to_string))
        .map(|url| {
            tracked(
                "library-web-url",
                div()
                    .id("library-web-url")
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(4.0))
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(move |_, _, cx| crate::effects::open_link(url.clone(), cx))
                    .child("View on GitHub")
                    .child(icon(Key::External, Size::Xs)),
            )
            .into_any_element()
        });
    let sync = sync::button(&page.read(cx).sync, cx);
    (web.is_some() || sync.is_some()).then(|| {
        div()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .children(web)
            .children(sync)
            .into_any_element()
    })
}

/// `toggleDocRail`, after the settings button as in `Root.tsx`.
pub fn rail_toggle(nav: &Navigation, cx: &App) -> Option<AnyElement> {
    let (page, detail) = open_doc(nav, cx)?;
    let t = tokens(cx);
    Some(
        tracked(
            "library-rail-toggle",
            div()
                .id("library-rail-toggle")
                .relative()
                .size(zpx(28.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(6.0))
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .on_click(move |_, _, cx| {
                    page.update(cx, |p, cx| {
                        p.memory.rail_hidden = !p.memory.rail_hidden;
                        p.persist(cx);
                        cx.notify();
                    });
                    detail.update(cx, |_, cx| cx.notify());
                })
                .child(icon(Key::Panels, Size::Md)),
        )
        .into_any_element(),
    )
}

/// What the shell keeps for the Library: its page, built on first visit, the search it opens on,
/// and New thought's form while its dialog holds it.
#[derive(Default)]
pub struct Library {
    pub page: Option<Entity<LibraryPage>>,
    arrival: Option<(Search, Option<String>, Option<String>)>,
    /// The shown doc's editor, so `go` can tell a leave would drop edits without reading the page.
    editor: Option<WeakEntity<TextEditor>>,
    /// A leave held for the page's unsaved-changes prompt.
    leaving: Option<Leave>,
    create: Option<WeakEntity<CreateDoc>>,
    /// `ThoughtsSyncStatus`'s, built in `Navigation::new` and updated on route changes.
    status_sync: Option<Entity<ThoughtsSync>>,
    /// Notified when route/arrival/leave changes so the window observer syncs `page` outside `render`.
    signal: Option<Entity<()>>,
    /// The open doc's web-URL read, watched so the title bar's action paints when it lands.
    web_url: Option<WebUrl>,
    _subs: Vec<gpui::Subscription>,
    #[cfg(test)]
    pub(crate) page_builds: usize,
    #[cfg(test)]
    pub(crate) status_sync_updates: usize,
    #[cfg(test)]
    pub(crate) web_url_watches: usize,
}

/// Leaving the Library: a route, or Go Back.
#[derive(Clone, Debug, PartialEq)]
pub enum Leave {
    Go(Route),
    Back,
}

impl Leave {
    pub(super) fn dump(&self) -> Value {
        match self {
            Self::Go(route) => route.dump(),
            Self::Back => Value::from("back"),
        }
    }
}

/// The editor a doc or file tab types into: the file tab itself, or a doc tab while editing.
pub fn text_editor(view: &AnyView, cx: &App) -> Option<Entity<TextEditor>> {
    view.clone().downcast::<TextEditor>().ok().or_else(|| {
        view.clone()
            .downcast::<DocPreviewTab>()
            .ok()
            .and_then(|t| t.read(cx).text_editor().cloned())
    })
}

impl Navigation {
    /// Wires Library's status-bar sync and route-transition observer once at shell construction.
    pub(crate) fn init_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.library.status_sync.is_none() {
            let sync = cx.new(|_| ThoughtsSync::new());
            self.library
                ._subs
                .push(cx.observe(&sync, |_, _, cx| cx.notify()));
            self.library.status_sync = Some(sync);
        }
        if self.library.signal.is_none() {
            let signal = cx.new(|_| ());
            self.library
                ._subs
                .push(cx.observe_in(&signal, window, |this, _, window, cx| {
                    this.sync_library(window, cx);
                }));
            self.library.signal = Some(signal);
        }
    }

    pub(crate) fn poke_library(&self, cx: &mut Context<Self>) {
        if let Some(signal) = &self.library.signal {
            signal.update(cx, |_, cx| cx.notify());
        }
    }

    /// Updates the status bar's `ThoughtsSync` on route transitions (outside `render`).
    pub(crate) fn sync_thoughts_status(&mut self, cx: &mut Context<Self>) {
        let Some(sync) = self.library.status_sync.clone() else {
            return;
        };
        let path = self.route.project_path().map(str::to_string);
        sync.update(cx, |s, cx| s.follow(path, cx));
        #[cfg(test)]
        {
            self.library.status_sync_updates += 1;
        }
    }

    /// `toggleLibraryNav` with no `from`: the last search, else the last project visited.
    /// `openProjectDocs` with one: that project's own last search, scoped to it.
    pub fn arrive_library(&mut self, from: Option<String>, cx: &mut Context<Self>) {
        let memory = &self.state.library;
        let projects = self.projects(cx).map(<[_]>::to_vec).unwrap_or_default();
        let opener = from
            .as_ref()
            .and_then(|path| projects.iter().find(|p| &p.path == path));
        let arrival = match opener {
            Some(p) => {
                let name = p.thoughts_project.clone();
                let saved = name.as_ref().and_then(|n| memory.by_project.get(n));
                let doc = name.as_ref().and_then(|n| memory.doc_by_project.get(n));
                let search = Search {
                    project: name,
                    ..saved.cloned().unwrap_or_default()
                };
                let doc = doc.cloned();
                (search, from, doc)
            }
            None => {
                let known = |n: &&String| {
                    projects
                        .iter()
                        .any(|p| p.thoughts_project.as_ref() == Some(*n))
                };
                let search = memory.last_search.clone().unwrap_or_else(|| Search {
                    project: memory.last_project.as_ref().filter(known).cloned(),
                    ..Search::default()
                });
                (search, None, memory.last_doc.clone())
            }
        };
        self.library.arrival = Some(arrival);
        self.poke_library(cx);
    }

    /// `navigate({ to: "/library", search: { doc, from } })`: the whole search resets, so the Library
    /// shows every thought with `id` open; an unsaved doc on screen asks first.
    pub fn show_doc(
        &mut self,
        id: String,
        from: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dirty = self
            .library
            .page
            .clone()
            .filter(|p| self.route == Route::Library && p.read(cx).dirty(cx));
        if let Some(page) = dirty {
            return page.update(cx, |p, cx| p.select(Some(id), window, cx));
        }
        self.land_doc(id, from, cx);
    }

    /// Home's way in: every project's thoughts with nothing filtered, the set Home counts.
    pub fn open_library_unscoped(&mut self, cx: &mut Context<Self>) {
        self.go(Route::Library, cx);
        self.library.arrival = Some((Search::default(), None, None));
        self.poke_library(cx);
        cx.notify();
    }

    /// `show_doc` without a window: an unsaved doc on screen asks once the route observer runs.
    pub fn land_doc(&mut self, id: String, from: Option<String>, cx: &mut Context<Self>) {
        self.go(Route::Library, cx);
        self.library.arrival = Some((Search::default(), from, Some(id)));
        self.poke_library(cx);
        cx.notify();
    }

    /// The status bar's `ThoughtsSyncStatus` for the shown project, labelled unless `compact`;
    /// `None` while it is hidden (`Root.tsx` passes `thoughts={null}` then).
    pub fn thoughts_sync_status(&self, compact: bool, cx: &App) -> Option<AnyElement> {
        let sync = self.library.status_sync.as_ref()?;
        sync::status(sync, compact, cx)
    }

    /// `doc.new` on the Library.
    pub fn on_doc_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self
            .library
            .page
            .as_ref()
            .and_then(|p| p.read(cx).search.project.clone());
        self.new_doc(scope, window, cx);
    }

    /// `nav.projectDocs`: a git project's docs; a folder project has none.
    pub fn open_project_docs(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self
            .route
            .project_path()
            .and_then(|path| self.project(path, cx))
            .filter(|p| p.source != ProjectSource::Folder)
        else {
            return;
        };
        self.go(Route::Library, cx);
        self.arrive_library(Some(project.path), cx);
    }

    /// Off the Library its own sync follows nothing, as `Root.tsx` mounts `LibrarySyncButton`
    /// only there: an off-page read that recovers would auto-sync a project nobody is looking at.
    /// The status bar's form keeps following the shown project, which is Tauri's app-wide hook.
    pub(crate) fn pause_library_sync(&mut self, cx: &mut Context<Self>) {
        if self.route != Route::Library {
            if let Some(page) = self.library.page.clone() {
                page.update(cx, |p, cx| p.pause(cx));
            }
        }
    }

    /// The shown project is the Library's default scope (`setLastProject`).
    pub(crate) fn remember_project(&mut self, cx: &App) {
        let visited = self
            .route
            .project_path()
            .and_then(|path| self.project(path, cx))
            .and_then(|p| p.thoughts_project);
        if visited.is_some() && visited != self.state.library.last_project {
            self.state.library.last_project = visited;
            self.save();
        }
    }

    fn sync_library_page(&mut self, page: &Entity<LibraryPage>, cx: &mut Context<Self>) {
        // The crumb's "View on GitHub" waits on its own read, which lands after the doc's.
        let web = page
            .read(cx)
            .shown()
            .map(|detail| detail.read(cx).web_url.clone());
        if self.library.web_url.as_ref().map(|(q, _)| q) != web.as_ref() {
            self.library.web_url = web.map(|q| {
                let observed = cx.observe(&q, |_, _, cx| cx.notify());
                #[cfg(test)]
                {
                    self.library.web_url_watches += 1;
                }
                (q, observed)
            });
        }
        self.library.editor = page.read(cx).editor(cx);
    }

    /// Builds `LibraryPage` on first visit and drains pending arrivals/leaves outside `render`.
    pub(crate) fn sync_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let memory = self.state.library.clone();
        let page = match &self.library.page {
            Some(page) => page.clone(),
            None if self.route == Route::Library => {
                let nav = cx.weak_entity();
                let page = cx.new(|cx| LibraryPage::new(nav, memory.clone(), window, cx));
                // The title bar's sync button and crumb repaint with them.
                let sync = page.read(cx).sync.clone();
                self.library
                    ._subs
                    .push(cx.observe(&sync, |_, _, cx| cx.notify()));
                self.library._subs.push(cx.observe(&page, |this, page, cx| {
                    this.sync_library_page(&page, cx);
                    cx.notify();
                }));
                self.library.page = Some(page.clone());
                #[cfg(test)]
                {
                    self.library.page_builds += 1;
                }
                page
            }
            None => return,
        };
        if let Some((search, from, doc)) = self.library.arrival.take() {
            page.update(cx, |p, cx| {
                p.arrive(search, from, doc, memory, window, cx);
            });
        } else if self.route == Route::Library && !page.read(cx).active {
            page.update(cx, |p, cx| p.resume(window, cx));
        }
        // If Library took arrival focus on the list, don't let Navigation's next render
        // refocus the shell over it.
        if self.route == Route::Library && page.read(cx).arrived {
            self.refocus = false;
        }
        self.sync_library_page(&page, cx);
        if let Some(leave) = self.library.leaving.take() {
            let page = page.clone();
            window.defer(cx, move |window, cx| {
                page.update(cx, |p, cx| p.leave(leave, window, cx))
            });
        }
        cx.notify();
    }

    pub(crate) fn render_library(&self) -> AnyElement {
        match &self.library.page {
            Some(page) => page.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// `useBlocker`: leaving the Library over unsaved edits waits for its prompt.
    pub(crate) fn hold_leave(&mut self, leave: Leave, cx: &mut Context<Self>) -> bool {
        let dirty = self.route == Route::Library
            && self
                .library
                .editor
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some_and(|e| e.read(cx).is_dirty());
        if dirty {
            self.library.leaving = Some(leave);
            self.poke_library(cx);
            cx.notify();
        }
        dirty
    }

    pub(crate) fn finish_leave(&mut self, leave: Leave, cx: &mut Context<Self>) {
        match leave {
            Leave::Go(route) => self.go_now(route, cx),
            Leave::Back => self.back_now(cx),
        }
    }

    /// `view.toggleProjectSidebar` on the Library folds its nav (`libraryCollapsed`).
    pub fn toggle_library_nav(&mut self, cx: &mut Context<Self>) {
        let collapsed = !self.state.library.nav_collapsed;
        self.state.library.nav_collapsed = collapsed;
        self.save();
        if let Some(page) = &self.library.page {
            page.update(cx, |p, cx| {
                p.memory.nav_collapsed = collapsed;
                cx.notify();
            });
        }
    }

    pub(crate) fn library_dump(&self, cx: &App) -> Value {
        let create = self
            .library
            .create
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .map_or(Value::Null, |f| f.read(cx).dump(cx));
        let status = self
            .library
            .status_sync
            .as_ref()
            .map_or(Value::Null, |s| s.read(cx).dump(cx));
        match self.library.page.as_ref().map(|p| p.read(cx).dump(cx)) {
            Some(Value::Object(mut page)) => {
                page.insert("create".into(), create);
                page.insert("statusSync".into(), status);
                Value::Object(page)
            }
            other => other.unwrap_or(Value::Null),
        }
    }
}

pub fn register(cx: &mut App) {
    kinds::register(DOC, tab::Kind, cx);
}

/// How many reads after a save fail before they reach the server.
#[cfg(any(debug_assertions, feature = "drive-bridge", feature = "test-support"))]
pub static FAIL_SAVED_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(debug_assertions, feature = "drive-bridge", feature = "test-support"))]
fn saved_read_fails() -> bool {
    use std::sync::atomic::Ordering;
    FAIL_SAVED_READS
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", feature = "test-support")))]
fn saved_read_fails() -> bool {
    false
}

/// Keyed by the id `get_doc` resolves: an indexed id or the doc's path.
pub(crate) struct Doc {
    pub id: String,
}

fn base(doc: Document) -> Base {
    let head = Head {
        meta: doc.meta,
        raw: doc.frontmatter,
        error: doc.fm_error,
        keys: doc.fm_keys,
        stale: false,
    };
    Base {
        text: doc.body,
        mtime: doc.mtime_ms,
        id: head.meta.id.clone(),
        label: head.meta.rel_path.clone(),
        title: Some(model::doc_title(&head.meta)),
        head: Some(Arc::new(head)),
    }
}

impl Source for Doc {
    fn path(&self) -> &str {
        &self.id
    }

    fn read(&self, client: Arc<RpcClient>) -> Fetched<Base> {
        let id = self.id.clone();
        Box::pin(async move { Ok(base(client.get_doc(id).await.map_err(UiError::from)?)) })
    }

    /// Then re-reads for the mtime and body the server wrote, unless another write beat the read.
    fn write(
        &self,
        client: Arc<RpcClient>,
        text: String,
        frontmatter: Option<FrontmatterEdit>,
        sent: Base,
    ) -> Fetched<Base> {
        let id = self.id.clone();
        Box::pin(async move {
            let frontmatter =
                frontmatter.unwrap_or_else(|| FrontmatterEdit::Patch(FmPatch::default()));
            let saved = client
                .save_doc_parts(id.clone(), text.clone(), frontmatter, sent.mtime)
                .await
                .map_err(UiError::from)?;
            let head = sent.head.as_ref().map(|h| {
                Arc::new(Head {
                    meta: saved.clone(),
                    stale: true,
                    ..Head::clone(h)
                })
            });
            let ours = Base {
                text,
                mtime: saved.mtime_ms,
                head,
                ..sent
            };
            let fresh = match saved_read_fails() {
                true => Err(UiError {
                    code: "read_failed".into(),
                    message: "The read after the save failed.".into(),
                    remedy: None,
                }),
                false => client.get_doc(id).await.map_err(UiError::from),
            };
            Ok(match fresh {
                Ok(fresh) if (fresh.mtime_ms - saved.mtime_ms).abs() < 0.5 => base(fresh),
                _ => ours,
            })
        })
    }

    fn conflict(&self) -> &'static str {
        "doc_conflict"
    }

    fn changed_by(&self, event: &RuntimeEvent, base: &Base) -> bool {
        match event {
            RuntimeEvent::ThoughtsIndexUpdated { ids, .. } => {
                ids.is_empty() || ids.contains(&base.id)
            }
            // A read toggle leaves the bytes alone.
            RuntimeEvent::DocStateChanged {
                ids,
                change: DocStateChange::Agent,
            } => ids.contains(&base.id),
            _ => false,
        }
    }

    fn preview<'a>(&self, text: &'a str) -> Option<&'a str> {
        Some(text)
    }

    fn look(&self) -> Look {
        Look::Prose
    }
}
