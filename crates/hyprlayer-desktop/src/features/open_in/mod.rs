//! Open in (`Root.tsx`'s `OpenInMenu`): the title bar's menu that opens the shown worktree, else
//! the project, in a detected app, or copies its path. Every action goes through the effects seam.

use std::sync::Arc;

use base64::Engine as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, Image, ImageFormat,
    InteractiveElement as _, IntoElement, Keystroke, MouseButton, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity,
    Window, div,
};
use gpui_component::FocusTrapElement as _;
use hyprlayer_client::editors::{self, EditorKind, EditorTarget, SshDestination};
use hyprlayer_client::hosts::Target;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::picture::picture;
use hyprlayer_ui::popover::{end_aligned, panel};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tip, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::config::Editors;
use crate::connection::Connection;
use crate::effects::{self, Effect};
use crate::io::Io;
use crate::keymap::Dismiss;
use crate::navigation::{Navigation, Toast, Tone};
use crate::plan_doc::basename;

const ID: &str = "open-in";
const PANEL: &str = "open-in:panel";
const COPY_PATH: &str = "copy-path";
const NO_REMOTE_EDITORS: &str = "No editors with remote support were detected";
/// `HEADER_APP_IMAGE`, and `appIcon`'s default for a row.
const TRIGGER_IMAGE: f32 = 20.0;
const ROW_IMAGE: f32 = 22.0;

/// A detected app, its icon decoded once.
struct Opener {
    target: EditorTarget,
    image: Option<Arc<Image>>,
}

impl Opener {
    fn new(target: EditorTarget) -> Self {
        let image = target.icon_data_url.as_deref().and_then(decode);
        Self { target, image }
    }
}

/// `data:<mime>;base64,<bytes>`, as `editors::icon_data_url` writes it.
fn decode(url: &str) -> Option<Arc<Image>> {
    let (mime, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    let format = ImageFormat::from_mime_type(mime)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

/// What an app shows (`appIcon`): its image, else a glyph for its kind.
enum Face<'a> {
    Image(&'a Arc<Image>),
    Glyph(Key),
}

impl Face<'_> {
    /// `headerAppIcon` takes `code` when nothing is detected.
    fn of(app: Option<&Opener>) -> Face<'_> {
        match app {
            Some(Opener {
                image: Some(image), ..
            }) => Face::Image(image),
            Some(app) => Face::Glyph(match app.target.kind {
                EditorKind::Files => Key::Folder,
                EditorKind::Terminal => Key::Terminal,
                EditorKind::Editor | EditorKind::Browser => Key::Code,
            }),
            None => Face::Glyph(Key::Code),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Face::Image(_) => "image",
            Face::Glyph(Key::Folder) => "folder",
            Face::Glyph(Key::Terminal) => "terminal",
            Face::Glyph(Key::Copy) => "copy",
            Face::Glyph(_) => "code",
        }
    }

    /// `rounded-[4px]` at `size`, or the glyph at `Icon`'s default 16.
    fn render(&self, size: f32) -> AnyElement {
        match self {
            Face::Image(image) => picture((*image).clone(), size, 4.0, || {
                icon(Key::Code, Size::Md).into_any_element()
            })
            .into_any_element(),
            Face::Glyph(key) => icon(*key, Size::Md).into_any_element(),
        }
    }
}

/// A row: an app, or Copy path last.
#[derive(Clone, Copy)]
enum Item<'a> {
    App(&'a Opener),
    CopyPath,
}

impl Item<'_> {
    fn key(&self) -> &str {
        match self {
            Item::App(app) => &app.target.id,
            Item::CopyPath => COPY_PATH,
        }
    }

    fn label(&self) -> &str {
        match self {
            Item::App(app) => &app.target.name,
            Item::CopyPath => "Copy path",
        }
    }

    fn face(&self) -> Face<'_> {
        match self {
            Item::App(app) => Face::of(Some(app)),
            Item::CopyPath => Face::Glyph(Key::Copy),
        }
    }

    /// What the toast says once the row ran: Copy path confirms, an app shows for itself.
    fn outcome(&self, dir: &str, result: Result<(), String>) -> Option<Toast> {
        match (self, result) {
            (Item::CopyPath, Ok(())) => {
                Some(Toast::new("Path copied", Tone::Ok).body(dir.to_string()))
            }
            (Item::App(_), Ok(())) => None,
            (Item::CopyPath, Err(e)) => {
                Some(Toast::new("Couldn't copy the path", Tone::Bad).body(e))
            }
            (Item::App(app), Err(e)) => Some(
                Toast::new(
                    format!("Couldn't open it in {}", app.target.name),
                    Tone::Bad,
                )
                .body(e),
            ),
        }
    }

    /// The effect on `dir`, and what a failure log calls it.
    fn action(&self, dir: &str, host: Option<&SshDestination>) -> (Result<Effect, String>, String) {
        match (self, host) {
            (Item::App(app), None) => (
                Ok(Effect::OpenPath {
                    path: dir.into(),
                    app: app.target.open_with.clone(),
                }),
                format!("opening in {}", app.target.name),
            ),
            (Item::App(app), Some(host)) => (
                editors::launch_remote(&app.target, host, dir).map(|command| Effect::OpenRemote {
                    program: command.get_program().to_string_lossy().into_owned(),
                    args: command
                        .get_args()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect(),
                }),
                format!("opening in {}", app.target.name),
            ),
            (Item::CopyPath, _) => (
                Ok(Effect::Copy {
                    text: dir.to_string(),
                }),
                "copying the path".into(),
            ),
        }
    }
}

/// `1`–`9` with no modifier: the row it numbers.
fn digit(keystroke: &Keystroke) -> Option<usize> {
    if keystroke.modifiers.modified() {
        return None;
    }
    keystroke
        .key
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=9).contains(n))
}

fn title(dir: &str) -> String {
    format!("Open {} in…", basename(dir))
}

pub struct OpenIn {
    nav: WeakEntity<Navigation>,
    apps: Vec<Opener>,
    remote: bool,
    detecting: bool,
    host: Option<SshDestination>,
    open: bool,
    failed: Option<String>,
    trigger: FocusHandle,
    focus: FocusHandle,
    /// Focus when it opened, handed back when it closes.
    restore: Option<FocusHandle>,
    /// `OpenInMenu`'s window keydown listener: number keys run rows wherever focus is.
    digits: Option<Subscription>,
    _detect: Option<Task<()>>,
}

impl OpenIn {
    pub fn new(
        nav: WeakEntity<Navigation>,
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let connection = connection.read(cx);
        let remote = matches!(connection.target(), Target::Remote(_));
        let host = match connection.target() {
            Target::Remote(host) => SshDestination::parse(&host.destination),
            _ => None,
        };
        let (apps, detect) = match (&connection.config().editors, remote) {
            (Editors::Fixed(list), false) => (list.clone(), None),
            (_, true) if host.is_none() => (Vec::new(), None),
            (source, _) => {
                let source = source.clone();
                let home = match &source {
                    Editors::Detect(registry) => registry.home.clone(),
                    Editors::Fixed(_) => None,
                };
                let on_host = host.clone().map(|host| (host, connection.ssh().clone()));
                let found = io.spawn(async move {
                    match source {
                        Editors::Fixed(list) => Ok(list),
                        Editors::Detect(registry) => {
                            tokio::task::spawn_blocking(move || match remote {
                                true => editors::detect_remote(&registry),
                                false => editors::detect(&registry),
                            })
                            .await
                        }
                    }
                });
                let io = io.clone();
                let task = cx.spawn(async move |this, cx| {
                    let found = match found.await {
                        Ok(Ok(found)) => found,
                        _ => {
                            log::warn!("editor detection failed");
                            Vec::new()
                        }
                    };
                    let Some((host, ssh)) = on_host else {
                        let _ = this.update(cx, |this, cx| this.detected(found, false, cx));
                        return;
                    };
                    let by_url = found.iter().filter(|t| editors::opens_by_url(t));
                    let by_url = by_url.cloned().collect();
                    let _ = this.update(cx, |this, cx| this.detected(by_url, true, cx));
                    let reaching =
                        io.spawn(async move { editors::reaching(found, home, &host, &ssh).await });
                    let reaching = reaching.await.unwrap_or_default();
                    let _ = this.update(cx, |this, cx| this.detected(reaching, false, cx));
                });
                (Vec::new(), Some(task))
            }
        };
        Self {
            nav,
            apps: apps.into_iter().map(Opener::new).collect(),
            remote,
            detecting: detect.is_some(),
            host,
            open: false,
            failed: None,
            trigger: cx.focus_handle().tab_index(0).tab_stop(true),
            focus: cx.focus_handle(),
            restore: None,
            digits: None,
            _detect: detect,
        }
    }

    fn detected(&mut self, apps: Vec<EditorTarget>, detecting: bool, cx: &mut Context<Self>) {
        self.apps = apps.into_iter().map(Opener::new).collect();
        self.detecting = detecting;
        cx.notify();
    }

    /// The shown workstream's worktree, else the project's path; `None` with no project.
    fn dir(&self, cx: &App) -> Option<String> {
        let nav = self.nav.upgrade()?;
        let nav = nav.read(cx);
        let project = nav.project(nav.route.project_path()?, cx)?;
        Some(
            nav.route
                .item()
                .and_then(|id| nav.workstream(id, cx))
                .map_or(project.path, |w| w.item.worktree_path),
        )
    }

    /// The detected apps that name what opens a path, in detected order, for Settings' pickers.
    pub fn openers(&self) -> Vec<EditorTarget> {
        self.apps
            .iter()
            .filter(|_| !self.remote)
            .filter(|a| a.target.open_with.is_some())
            .map(|a| a.target.clone())
            .collect()
    }

    /// The first editor, else the first app that isn't the file manager.
    fn default_app(&self) -> Option<&Opener> {
        self.apps
            .iter()
            .find(|a| matches!(a.target.kind, EditorKind::Editor))
            .or_else(|| self.apps.iter().find(|a| a.target.id != "files"))
    }

    /// `useDefaultEditor`: what a file's Open button opens it with.
    pub fn default_editor(&self) -> Option<&EditorTarget> {
        self.default_app()
            .filter(|_| !self.remote)
            .map(|a| &a.target)
    }

    /// The default app, the rest in detected order, then Copy path.
    fn items(&self) -> Vec<Item<'_>> {
        let first = self.default_app();
        first
            .into_iter()
            .chain(
                self.apps
                    .iter()
                    .filter(|a| first.is_none_or(|f| f.target.id != a.target.id)),
            )
            .map(Item::App)
            .chain([Item::CopyPath])
            .collect()
    }

    fn none_remote(&self) -> bool {
        self.remote && !self.detecting && self.apps.is_empty()
    }

    fn tooltip(&self, dir: &str) -> String {
        match self.none_remote() {
            true => NO_REMOTE_EDITORS.to_string(),
            false => title(dir),
        }
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        } else {
            self.open = true;
            self.restore = window.focused(cx).filter(|f| f != &self.trigger);
            self.focus.focus(window, cx);
            self.digits = Some(self.listen_for_digits(cx));
            cx.notify();
        }
    }

    /// Open for the Escape order; `dir` is left out, as reading it would re-enter Navigation.
    pub(crate) fn shown(&self) -> bool {
        self.open
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.digits = None;
        if self.focus.contains_focused(window, cx) {
            match self.restore.take() {
                Some(f) => f.focus(window, cx),
                // Navigation takes it back on its next render.
                None => window.blur(cx),
            }
        }
        cx.notify();
    }

    /// Closes, then runs row `index`, as `OpenInMenu`'s click and number keys do.
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.dir(cx) else {
            return;
        };
        let Some((effect, what)) = self
            .items()
            .get(index)
            .map(|item| item.action(&dir, self.host.as_ref()))
        else {
            return;
        };
        self.close(window, cx);
        let result = effect.and_then(|effect| effects::try_run(effect, cx));
        self.failed = result
            .as_ref()
            .err()
            .map(|e| format!("{what} failed: {e}"))
            .inspect(|failed| log::error!("{failed}"));
        let failed = result.is_err();
        let toast = self
            .items()
            .get(index)
            .and_then(|item| item.outcome(&dir, result));
        let this = cx.entity().downgrade();
        let toast = toast.map(|t| {
            if failed {
                t.action("Try again", move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.activate(index, window, cx));
                })
            } else {
                t
            }
        });
        if let Some(toast) = toast {
            let _ = self.nav.update(cx, |n, cx| n.show_toast(toast, cx));
        }
    }

    fn listen_for_digits(&self, cx: &mut Context<Self>) -> Subscription {
        let this = cx.entity().downgrade();
        cx.intercept_keystrokes(move |event, window, cx| {
            let Some(entity) = this.upgrade() else {
                return;
            };
            let row = digit(&event.keystroke).filter(|n| {
                let menu = entity.read(cx);
                menu.open && *n <= menu.items().len()
            });
            if let Some(n) = row {
                cx.stop_propagation();
                entity.update(cx, |this, cx| this.activate(n - 1, window, cx));
            }
        })
    }

    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            cx.propagate();
            return;
        }
        self.close(window, cx);
    }

    pub fn dump(&self, cx: &App) -> Value {
        let dir = self.dir(cx);
        let items: Vec<Value> = self
            .items()
            .iter()
            .enumerate()
            .map(|(i, item)| {
                json!({
                    "key": item.key(),
                    "label": item.label(),
                    "number": (i < 9).then_some(i + 1),
                    "icon": item.face().name(),
                    "openWith": match item {
                        Item::App(app) => app.target.open_with.as_deref(),
                        Item::CopyPath => None,
                    },
                })
            })
            .collect();
        json!({
            "shown": dir.is_some(),
            "open": self.open && dir.is_some(),
            "title": dir.as_deref().map(title),
            "dir": dir,
            "default": self.default_app().map(|a| &a.target.id),
            "face": Face::of(self.default_app()).name(),
            "items": items,
            "detecting": self.detecting,
            "tooltip": dir.as_deref().map(|dir| self.tooltip(dir)),
            "failed": self.failed,
        })
    }
}

impl OpenIn {
    /// `MenuItem`: `px-2.5 py-1.5 text-body text-ink`, its icon, label and dim number.
    fn row(&self, index: usize, item: Item, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id: SharedString = format!("open-in:item:{}", item.key()).into();
        let number = (index < 9).then(|| {
            tracked_with(
                || format!("{id}:number"),
                div()
                    .relative()
                    .flex_none()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim.opacity(0.6))
                    .child((index + 1).to_string()),
            )
        });
        tracked(
            id.clone(),
            div()
                .id(id.clone())
                .relative()
                .w_full()
                .px(zpx(10.0))
                .py(zpx(6.0))
                .rounded(zpx(3.0))
                .typed(Type::Body)
                .text_color(t.ink)
                .tab_index(0)
                .hover(move |s| s.bg(t.panel_2))
                .focus_visible(move |s| s.bg(t.panel_2))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .child(tracked_with(
                            || format!("{id}:icon"),
                            div()
                                .relative()
                                .flex()
                                .flex_none()
                                .child(item.face().render(ROW_IMAGE)),
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(item.label().to_string()),
                        )
                        .children(number),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx))),
        )
        .into_any_element()
    }

    fn render_panel(&mut self, dir: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let header = tracked(
            "open-in:header",
            div()
                .relative()
                .px(zpx(10.0))
                .pt(zpx(6.0))
                .pb(zpx(8.0))
                .border_b_1()
                .border_color(t.edge_2)
                .child(
                    div()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child("Open this worktree in"),
                )
                .child(tracked(
                    "open-in:dir",
                    div()
                        .relative()
                        .mt(zpx(2.0))
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(dir.to_string()),
                )),
        );
        let rows: Vec<AnyElement> = self
            .items()
            .into_iter()
            .enumerate()
            .map(|(i, item)| self.row(i, item, cx))
            .collect();
        tracked(
            PANEL,
            panel(cx)
                .id(PANEL)
                .relative()
                .block_mouse_except_scroll()
                .min_w(zpx(240.0))
                .max_w(zpx(320.0))
                .child(header)
                .children(rows),
        )
        .focus_trap("open-in:trap", &self.focus)
    }

    fn render_trigger(&self, dir: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let open = self.open;
        let tooltip = self.tooltip(dir);
        tracked(
            ID,
            div()
                .id(ID)
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(zpx(6.0))
                .h(zpx(26.0))
                .pl(zpx(8.0))
                .pr(zpx(6.0))
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.edge)
                .typed(Type::Ui)
                .font_weight(FontWeight::SEMIBOLD)
                .track_focus(&self.trigger)
                .map(|el| {
                    if open {
                        el.bg(t.edge.opacity(0.6)).text_color(t.ink)
                    } else {
                        el.text_color(t.ink_2)
                            .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                            .focus_visible(move |s| s.bg(t.edge.opacity(0.5)))
                    }
                })
                .child(Face::of(self.default_app()).render(TRIGGER_IMAGE))
                .child("Open")
                .child(
                    div()
                        .flex()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronDown, Size::Xs)),
                )
                // A pending tooltip would otherwise open over the menu.
                .when(!open, |el| el.tooltip(tip(tooltip)))
                // The title bar would turn a press that moves into a window drag.
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
        )
    }
}

impl Render for OpenIn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dir = self.dir(cx);
        if dir.is_none() && self.open {
            self.open = false;
        }
        if !self.open && self.focus.contains_focused(window, cx) {
            let restore = self.restore.take();
            window.defer(cx, move |window, cx| match restore {
                Some(f) => f.focus(window, cx),
                None => window.blur(cx),
            });
        }
        let Some(dir) = dir else {
            // `hidden`, so the title bar's row keeps no gap for it.
            return div().hidden();
        };
        let trigger = self.render_trigger(&dir, cx);
        let menu = self.open.then(|| {
            let this = cx.entity().downgrade();
            let dismiss = move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |o, cx| o.close(window, cx));
            };
            let panel = self.render_panel(&dir, cx);
            end_aligned(ID, None, zpx(4.0), panel, dismiss, window, cx)
        });
        // Its own `Desktop` scope: focus inside sits outside Navigation's, where Escape binds.
        div()
            .relative()
            .flex_none()
            .key_context("Desktop")
            .on_action(cx.listener(Self::on_dismiss))
            .child(trigger)
            .children(menu)
    }
}
