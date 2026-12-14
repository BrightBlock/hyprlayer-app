//! An installed or found skill (`SkillDetail.tsx`) in `SkillDetailFrame.tsx`: header, the
//! Instructions and Files tabs, and the rail.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, anchored, div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::EditorState;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::hosts::Target;
use hyprlayer_core::skill_sources::SkillInstallPreview;
use hyprlayer_core::skills::{SkillAssetText, SkillFile};
use hyprlayer_models::SkillScope;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::editor::{Look, code_editor, editor};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::markdown;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};
use serde_json::{Value, json};

use super::widgets::spinner;
use super::{
    MAX_SKILL_ASSETS, Place, Refresh, SkillTab, call_in, file_count, file_rows, frontmatter_value,
    location, preapproved_tools, short_sha, skill_body, skill_folder, skill_scope, source_label,
    target_badge, token_line,
};
use crate::error::UiError;
use crate::features::agents::AgentTab;
use crate::features::workshop::chrome::{Btn, detail_width, error_note, menu_item, strip_tab};
use crate::format::{format_bytes, plural};
use crate::query::{Query, fetch};
use crate::services::Services;

/// `SkillDetailFrame`: header and tabs over the body, with the rail beside it from 720px.
pub fn detail_frame(
    header: AnyElement,
    tabs: Vec<AnyElement>,
    body: AnyElement,
    rail: Vec<AnyElement>,
    wide: &Entity<bool>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let is_wide = *wide.read(cx);
    let beside = detail_width(window, cx) >= 720.0;
    let column = move |el: gpui::Div| {
        el.mx_auto()
            .w_full()
            .px(zpx(32.0))
            .when(!is_wide, |el| el.max_w(zpx(1280.0)))
    };
    let toggle = {
        let wide = wide.clone();
        tracked(
            "skill-detail-wide",
            div()
                .id("skill-detail-wide")
                .relative()
                .size(zpx(32.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(move |_, _, cx| {
                    wide.update(cx, |w, cx| {
                        *w = !*w;
                        cx.notify();
                    })
                })
                .child(icon(
                    if is_wide { Key::Narrow } else { Key::Widen },
                    IconSize::Sm,
                )),
        )
    };
    let rail = div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(zpx(24.0))
        .py(zpx(24.0))
        .map(|el| {
            if beside {
                el.w(zpx(248.0))
            } else {
                el.border_t_1().border_color(t.edge)
            }
        })
        .children(rail);
    div()
        .size_full()
        .min_w_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div().flex_none().border_b_1().border_color(t.edge).child(
                column(div()).pt(zpx(24.0)).child(header).child(
                    div()
                        .mt(zpx(16.0))
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .child(
                            div()
                                .h(zpx(36.0))
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(zpx(6.0))
                                .children(tabs),
                        )
                        .child(toggle),
                ),
            ),
        )
        .child(
            div()
                .id("skill-detail-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    column(div())
                        .flex()
                        .when(beside, |el| el.flex_row().items_start())
                        .when(!beside, |el| el.flex_col())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .py(zpx(24.0))
                                .when(beside, |el| el.pr(zpx(40.0)))
                                .child(body),
                        )
                        .child(rail),
                ),
        )
        .into_any_element()
}

/// `RailSection`.
pub fn rail_section(title: &str, rows: Vec<AnyElement>, cx: &App) -> AnyElement {
    div()
        .child(
            div()
                .mb(zpx(8.0))
                .typed(Type::Label)
                .text_color(tokens(cx).ink_dim)
                .child(title.to_uppercase()),
        )
        .child(div().flex().flex_col().gap(zpx(6.0)).children(rows))
        .into_any_element()
}

/// `RailRow`.
pub fn rail_row(label: &str, value: impl IntoElement, mono: bool, cx: &App) -> AnyElement {
    let t = tokens(cx);
    div()
        .flex()
        .gap(zpx(12.0))
        .child(
            div()
                .w(zpx(88.0))
                .flex_none()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .typed(if mono { Type::Meta } else { Type::Ui })
                .text_color(t.ink)
                .child(value),
        )
        .into_any_element()
}

/// `RepoLink`: opens the GitHub repo in the system browser.
pub fn repo_link(repo: &str, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let id = SharedString::from(format!("skill-repo:{repo}"));
    let url = format!("https://github.com/{repo}");
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .max_w_full()
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .cursor_pointer()
            .text_color(t.ink)
            .border_b_1()
            .border_color(t.edge)
            .hover(move |s| s.border_color(t.ink_dim))
            .on_click(move |_, _, cx| crate::effects::open_link(url.clone(), cx))
            .child(div().truncate().child(repo.to_string()))
            .child(icon(Key::External, IconSize::Xs)),
    )
    .into_any_element()
}

pub enum DetailEvent {
    Tab(SkillTab),
    Removed,
    OpenAgent(String, AgentTab),
    Review(Box<SkillInstallPreview>, SkillScope),
}

/// `ConfirmDialog` for Remove: open while `Some`, latched while busy.
struct Removing {
    busy: bool,
    error: Option<UiError>,
}

type Text = Entity<Query<(Option<String>, String), String>>;
type Asset = Entity<Query<(Option<String>, String, String), SkillAssetText>>;

pub struct SkillDetail {
    services: Services,
    place: Place,
    refresh: Refresh,
    wide: Entity<bool>,
    skill: SkillFile,
    update_available: bool,
    /// The agents that preload it: path, name and their library tab.
    attached: Vec<(String, String, AgentTab)>,
    tab: SkillTab,
    text: Text,
    instructions: markdown::Store,
    picked: String,
    asset: Asset,
    /// `FileViewer`'s read-only CodeMirror for the picked file's read text.
    code: Option<Entity<EditorState>>,
    /// The code view's content height at the last render; it grows to fit, as CodeMirror does.
    code_height: f64,
    menu_open: bool,
    previewing: bool,
    /// The library's update queue or a review is open, and it takes one review at a time.
    reviewing: bool,
    preview_error: Option<UiError>,
    removing: Option<Removing>,
    _asset_subscription: Subscription,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DetailEvent> for SkillDetail {}

fn read_text(
    services: &Services,
    project: Option<String>,
    path: String,
    cx: &mut Context<SkillDetail>,
) -> Text {
    services.query(
        (project, path),
        &[],
        fetch(
            |c: Arc<RpcClient>, (p, path): (Option<String>, String)| async move {
                c.read_skill_file(p, path).await
            },
        ),
        cx,
    )
}

fn read_asset(
    services: &Services,
    project: Option<String>,
    skill: String,
    rel: String,
    cx: &mut Context<SkillDetail>,
) -> Asset {
    services.query(
        (project, skill, rel),
        &[],
        fetch(
            |c: Arc<RpcClient>, (p, skill, rel): (Option<String>, String, String)| async move {
                c.read_skill_asset(p, skill, rel).await
            },
        ),
        cx,
    )
}

impl SkillDetail {
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        services: Services,
        place: Place,
        refresh: Refresh,
        wide: Entity<bool>,
        skill: SkillFile,
        tab: SkillTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = read_text(&services, place.project.clone(), skill.path.clone(), cx);
        let picked = "SKILL.md".to_string();
        let asset = read_asset(
            &services,
            place.project.clone(),
            skill.path.clone(),
            picked.clone(),
            cx,
        );
        let subscriptions = vec![
            cx.observe(&refresh.written, |this, _, cx| {
                this.text.update(cx, |q, cx| q.invalidate(cx));
                this.asset.update(cx, |q, cx| q.invalidate(cx));
            }),
            cx.observe(&wide, |_, _, cx| cx.notify()),
            cx.observe(&text, |_, _, cx| cx.notify()),
        ];
        let asset_subscription = cx.observe_in(&asset, window, |this, _, window, cx| {
            this.show_file(window, cx)
        });
        Self {
            services,
            place,
            refresh,
            wide,
            skill,
            update_available: false,
            attached: Vec::new(),
            tab,
            text,
            instructions: markdown::Store::default(),
            picked,
            asset,
            code: None,
            code_height: 0.,
            menu_open: false,
            previewing: false,
            reviewing: false,
            preview_error: None,
            removing: None,
            _asset_subscription: asset_subscription,
            _subscriptions: subscriptions,
        }
    }

    /// The library's latest copy of the row, its update badge, who loads it, and its review state.
    pub fn sync(
        &mut self,
        skill: SkillFile,
        update_available: bool,
        attached: Vec<(String, String, AgentTab)>,
        reviewing: bool,
        _cx: &mut Context<Self>,
    ) {
        self.skill = skill;
        self.update_available = update_available;
        self.attached = attached;
        self.reviewing = reviewing;
    }

    fn set_tab(&mut self, tab: SkillTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.emit(DetailEvent::Tab(tab));
        cx.notify();
    }

    fn pick_file(&mut self, rel: String, window: &mut Window, cx: &mut Context<Self>) {
        if rel == self.picked {
            return;
        }
        self.asset = read_asset(
            &self.services,
            self.place.project.clone(),
            self.skill.path.clone(),
            rel.clone(),
            cx,
        );
        self._asset_subscription = cx.observe_in(&self.asset, window, |this, _, window, cx| {
            this.show_file(window, cx)
        });
        self.picked = rel;
        cx.notify();
    }

    fn show_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.asset.read(cx).last().and_then(|a| a.text.clone());
        self.code = text.map(|text| {
            let code = code_editor(Some(&self.picked), &text, Look::Code, window, cx);
            // Its height follows the text, so no blank rows below the last line.
            code.update(cx, |c, cx| {
                c.set_scroll_beyond_last_line(Some(0), window, cx)
            });
            code
        });
        self.code_height = 0.;
        cx.notify();
    }

    /// The editor fills its box, so the box takes the height its last layout measured, and the
    /// page scrolls as it does around CodeMirror.
    fn render_code(
        &mut self,
        code: Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.code_height = code.read(cx).content_height_f64();
        let measured = code.clone();
        cx.on_next_frame(window, move |this, _, cx| {
            if measured.read(cx).content_height_f64() != this.code_height {
                cx.notify();
            }
        });
        let height = (self.code_height > 0.).then(|| gpui::px(self.code_height as f32));
        tracked(
            "skill-file-text",
            div()
                .relative()
                .when_some(height, |el, h| el.h(h))
                .child(editor(&code, true, Look::Code, cx).h(gpui::relative(1.))),
        )
        .into_any_element()
    }

    /// "Review update": an update preview, approved in the library's review dialog.
    fn review_update(&mut self, cx: &mut Context<Self>) {
        if self.previewing || self.reviewing {
            return;
        }
        self.previewing = true;
        self.preview_error = None;
        cx.notify();
        let scope = skill_scope(&self.skill);
        let (project, name) = (
            self.place.project.clone(),
            skill_folder(&self.skill).to_string(),
        );
        self.services.call(
            move |c| async move { c.preview_skill_update(project, scope, name).await },
            move |this: &mut Self, result, cx| {
                this.previewing = false;
                match result {
                    Ok(preview) => cx.emit(DetailEvent::Review(Box::new(preview), scope)),
                    Err(e) => this.preview_error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        self.menu_open = false;
        crate::effects::run(
            crate::effects::Effect::Copy {
                text: self.skill.dir.clone(),
            },
            cx,
        );
        self.refresh.toast("Path copied", &self.skill.dir, cx);
        cx.notify();
    }

    /// Escape closes the More menu; false when it wasn't open.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let open = std::mem::take(&mut self.menu_open);
        cx.notify();
        open
    }

    fn remote(&self, cx: &App) -> Option<String> {
        match self.services.connection.read(cx).target() {
            Target::Remote(host) => Some(if host.label.is_empty() {
                host.destination.clone()
            } else {
                host.label.clone()
            }),
            _ => None,
        }
    }

    fn ask_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu_open = false;
        self.removing = Some(Removing {
            busy: false,
            error: None,
        });
        open_remove_dialog(cx.entity(), window, cx);
        cx.notify();
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.removing {
            Some(r) if !r.busy => {
                r.busy = true;
                r.error = None;
            }
            _ => return,
        }
        cx.notify();
        let scope = skill_scope(&self.skill);
        let (project, name) = (
            self.place.project.clone(),
            skill_folder(&self.skill).to_string(),
        );
        call_in(
            &self.services,
            move |c| async move { c.remove_skill(project, scope, name).await },
            |this: &mut Self, result, window, cx| {
                match result {
                    Ok(()) => {
                        this.refresh.after_write(cx);
                        this.removing = None;
                        window.close_dialog(cx);
                        this.refresh.toast("Skill removed", &this.skill.name, cx);
                        cx.emit(DetailEvent::Removed);
                    }
                    Err(e) => {
                        if let Some(r) = &mut this.removing {
                            r.busy = false;
                            r.error = Some(e);
                        }
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn render_header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let menu = self.menu_open.then(|| self.render_menu(window, cx));
        let s = &self.skill;
        let badges = [
            Some(badge(source_label(s), Tone::Dim, cx)),
            s.managed.then(|| badge("Managed", Tone::Accent, cx)),
            s.user_only.then(|| badge("User-only", Tone::Dim, cx)),
        ]
        .into_iter()
        .flatten();
        let error = self.preview_error.as_ref().map(|e| {
            let dismiss = cx.listener(|this, _, _, cx| {
                this.preview_error = None;
                cx.notify();
            });
            div().mt(zpx(8.0)).child(error_note(
                "skill-detail-error",
                e,
                Some(Box::new(dismiss)),
                cx,
            ))
        });
        let review = (s.installed && self.update_available).then(|| {
            Btn::new("skill-review-update", "Review update")
                .primary()
                .small()
                .busy(self.previewing)
                .disabled(self.reviewing)
                .render(cx.listener(|this, _, _, cx| this.review_update(cx)), cx)
        });
        let more = tracked(
            "skill-more",
            div()
                .id("skill-more")
                .relative()
                .size(zpx(32.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.menu_open = !this.menu_open;
                    cx.notify();
                }))
                .child(icon(Key::More, IconSize::Sm)),
        );
        div()
            .flex()
            .items_start()
            .gap(zpx(16.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(
                                div()
                                    .truncate()
                                    .typed(Type::H3)
                                    .text_color(t.ink)
                                    .child(s.name.clone()),
                            )
                            .children(badges),
                    )
                    .when(!s.description.is_empty(), |el| {
                        el.child(
                            div()
                                .mt(zpx(4.0))
                                .max_w(zpx(640.0))
                                .line_clamp(2)
                                .text_ellipsis()
                                .typed(Type::Body)
                                .line_height(Type::Body.leading(PROSE))
                                .text_color(t.ink_2)
                                .child(s.description.clone()),
                        )
                    })
                    .children(error),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .children(review)
                    .child(more)
                    .children(menu),
            )
            .into_any_element()
    }

    /// The header's More actions: Copy path, reveal (a remote server's path isn't on this
    /// machine) and, for an installed skill, Remove.
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let remote = self.remote(cx);
        let item = |id: &'static str, label: &'static str, danger: bool, enabled: bool| {
            menu_item(id, label, danger, !enabled, None, cx)
        };
        let reveal_label = if cfg!(target_os = "macos") {
            "Reveal in Finder"
        } else {
            "Show in folder"
        };
        let dir = self.skill.dir.clone();
        let installed = self.skill.installed;
        let items = [
            Some(
                item("skill-menu:copy", "Copy path", false, true)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_path(cx)))
                    .into_any_element(),
            ),
            Some(
                item("skill-menu:reveal", reveal_label, false, remote.is_none())
                    .when(remote.is_none(), |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.menu_open = false;
                            cx.reveal_path(std::path::Path::new(&dir));
                            cx.notify();
                        }))
                    })
                    .into_any_element(),
            ),
            installed.then(|| div().my(zpx(4.0)).h(zpx(1.0)).bg(t.edge).into_any_element()),
            installed.then(|| {
                item("skill-menu:remove", "Remove…", true, true)
                    .on_click(cx.listener(|this, _, window, cx| this.ask_remove(window, cx)))
                    .into_any_element()
            }),
        ]
        .into_iter()
        .flatten();
        let size = window.viewport_size();
        let backdrop = hyprlayer_ui::popover::layer(
            hyprlayer_ui::popover::Layer::Page,
            anchored()
                .position(gpui::point(gpui::px(0.0), gpui::px(0.0)))
                .child(
                    div()
                        .id("skill-menu-backdrop")
                        .w(size.width)
                        .h(size.height)
                        .occlude()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.menu_open = false;
                                cx.notify();
                            }),
                        ),
                ),
        );
        let panel = hyprlayer_ui::popover::layer(
            hyprlayer_ui::popover::Layer::Page,
            anchored()
                .snap_to_window_with_margin(gpui::px(8.0))
                .child(tracked(
                    "skill-menu",
                    div()
                        .id("skill-menu")
                        .relative()
                        .mt(zpx(38.0))
                        .w(zpx(180.0))
                        .rounded(zpx(5.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .p(zpx(4.0))
                        .shadow_md()
                        .flex()
                        .flex_col()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(items),
                )),
        );
        div()
            .absolute()
            .top_0()
            .right_0()
            .w(zpx(180.0))
            .child(backdrop)
            .child(panel)
            .into_any_element()
    }

    fn render_instructions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let q = self.text.read(cx);
        let body = match (q.last(), q.error()) {
            (_, Some(e)) => return error_note("skill-text-error", e, None, cx),
            (None, None) => return spinner(cx).into_any_element(),
            (Some(text), None) => skill_body(text).trim().to_string(),
        };
        if body.is_empty() {
            return div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("SKILL.md has no instructions")
                .into_any_element();
        }
        let state = self.instructions.sync("body", &body, cx);
        tracked(
            "skill-instructions",
            div()
                .relative()
                .flex()
                .flex_col()
                .text_color(t.ink)
                .child(markdown::view(&state, cx).mt(-markdown::lead(&body))),
        )
        .into_any_element()
    }

    fn render_files(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let rows = file_rows(&self.skill);
        let selected = if rows.iter().any(|r| !r.dir && r.path == self.picked) {
            self.picked.clone()
        } else {
            "SKILL.md".to_string()
        };
        let side = detail_width(window, cx) >= 960.0;
        let list: Vec<AnyElement> = rows
            .iter()
            .map(|row| {
                let indent = zpx(8.0 + row.depth as f32 * 16.0);
                if row.dir {
                    return div()
                        .h(zpx(28.0))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .pl(indent)
                        .pr(zpx(8.0))
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(icon(Key::Folder, IconSize::Sm))
                        .child(div().truncate().child(row.name.clone()))
                        .into_any_element();
                }
                let on = row.path == selected;
                let id = SharedString::from(format!("skill-file:{}", row.path));
                let rel = row.path.clone();
                tracked(
                    id.clone(),
                    div()
                        .id(id)
                        .relative()
                        .h(zpx(28.0))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .pl(indent)
                        .pr(zpx(8.0))
                        .rounded(zpx(6.0))
                        .cursor_pointer()
                        .map(|el| {
                            if on {
                                el.bg(t.accent.opacity(0.1))
                            } else {
                                el.hover(move |s| s.bg(t.edge.opacity(0.5)))
                            }
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_file(rel.clone(), window, cx)
                        }))
                        .child(
                            div()
                                .text_color(t.ink_dim)
                                .child(icon(Key::File, IconSize::Sm)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink)
                                .child(row.name.clone()),
                        )
                        .children(row.bytes.map(|b| {
                            div()
                                .flex_none()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(format_bytes(b))
                        })),
                )
                .into_any_element()
            })
            .collect();
        let capped = (self.skill.assets.len() == MAX_SKILL_ASSETS).then(|| {
            div()
                .px(zpx(8.0))
                .pt(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(format!("Showing the first {MAX_SKILL_ASSETS} files found"))
        });
        let asset = self.asset.read(cx);
        let size = asset.last().map(|a| format_bytes(a.bytes));
        let read = (
            asset.error().cloned(),
            asset.last().map(|a| a.text.is_some()),
        );
        let viewer_body = match (read, self.code.clone()) {
            ((Some(e), _), _) => div()
                .p(zpx(12.0))
                .child(error_note("skill-file-error", &e, None, cx))
                .into_any_element(),
            ((None, Some(true)), Some(code)) => self.render_code(code, window, cx),
            ((None, None | Some(true)), _) => spinner(cx).into_any_element(),
            ((None, Some(false)), _) => div()
                .px(zpx(12.0))
                .py(zpx(24.0))
                .flex()
                .justify_center()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("Binary or too large to show")
                .into_any_element(),
        };
        let viewer = div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.edge)
            .child(
                div()
                    .h(zpx(36.0))
                    .flex()
                    .items_center()
                    .gap(zpx(12.0))
                    .border_b_1()
                    .border_color(t.edge.opacity(0.6))
                    .bg(t.panel_2)
                    .px(zpx(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(selected.clone()),
                    )
                    .children(size.map(|s| {
                        div()
                            .flex_none()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(s)
                    })),
            )
            .child(viewer_body);
        div()
            .flex()
            .gap(zpx(16.0))
            .map(|el| {
                if side {
                    el.flex_row().items_start()
                } else {
                    el.flex_col()
                }
            })
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .when(side, |el| el.w(zpx(240.0)))
                    .children(list)
                    .children(capped),
            )
            .child(viewer)
            .into_any_element()
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let s = &self.skill;
        let origin = s.origin.as_ref();
        let source = [
            origin.map(|o| rail_row("Repository", repo_link(&o.repo, cx), true, cx)),
            origin
                .filter(|o| !o.path.is_empty())
                .map(|o| rail_row("Path", o.path.clone(), true, cx)),
            origin.map(|o| {
                rail_row(
                    "Commit",
                    div()
                        .child(
                            div()
                                .flex()
                                .gap(zpx(4.0))
                                .child(short_sha(&o.commit).to_string())
                                .child(div().text_color(t.ink_dim).child(o.git_ref.clone())),
                        )
                        .when(self.update_available, |el| {
                            el.child(
                                div()
                                    .mt(zpx(2.0))
                                    .typed(Type::Ui)
                                    .text_color(t.accent)
                                    .child("Update available"),
                            )
                        }),
                    true,
                    cx,
                )
            }),
            Some(rail_row(
                "Location",
                location(s, self.place.name.as_deref()),
                true,
                cx,
            )),
            (s.installed && !s.targets.is_empty()).then(|| {
                rail_row(
                    "For",
                    div().flex().flex_wrap().gap(zpx(4.0)).children(
                        s.targets
                            .iter()
                            .map(|t| badge(target_badge(*t), Tone::Dim, cx)),
                    ),
                    false,
                    cx,
                )
            }),
        ];
        let loaded = if self.attached.is_empty() {
            vec![
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("No agents preload it")
                    .into_any_element(),
            ]
        } else {
            self.attached
                .iter()
                .map(|(path, name, tab)| {
                    let id = SharedString::from(format!("skill-loaded-by:{path}"));
                    let (path, tab) = (path.clone(), *tab);
                    tracked(
                        id.clone(),
                        div()
                            .id(id)
                            .relative()
                            .max_w_full()
                            .truncate()
                            .cursor_pointer()
                            .typed(Type::Ui)
                            .text_color(t.ink)
                            .border_b_1()
                            .border_color(t.edge)
                            .hover(move |s| s.border_color(t.ink_dim))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(DetailEvent::OpenAgent(path.clone(), tab))
                            }))
                            .child(name.clone()),
                    )
                    .into_any_element()
                })
                .collect()
        };
        let tools = preapproved_tools(s);
        let pre: AnyElement = if tools.is_empty() {
            div().child("None").into_any_element()
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap(zpx(4.0))
                .children(tools.into_iter().map(|tool| {
                    div()
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(zpx(6.0))
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .child(tool)
                }))
                .into_any_element()
        };
        let bytes = s.assets.iter().map(|a| a.bytes).sum::<f64>() + s.bytes;
        let invocation = [
            Some(rail_row(
                "Invoked by",
                if s.user_only {
                    "User only"
                } else {
                    "Model and user"
                },
                false,
                cx,
            )),
            Some(rail_row("Slash", format!("/{}", s.slash_name), true, cx)),
            frontmatter_value(s, "argument-hint")
                .map(|arg| rail_row("Argument", arg.to_string(), true, cx)),
            Some(rail_row(
                "Model",
                frontmatter_value(s, "model")
                    .unwrap_or("Inherit")
                    .to_string(),
                false,
                cx,
            )),
        ];
        vec![
            rail_section("Source", source.into_iter().flatten().collect(), cx),
            rail_section(
                "Loaded by",
                vec![
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(zpx(4.0))
                        .children(loaded)
                        .into_any_element(),
                ],
                cx,
            ),
            rail_section("Invocation", invocation.into_iter().flatten().collect(), cx),
            rail_section("Access", vec![rail_row("Pre-approved", pre, false, cx)], cx),
            rail_section(
                "Size",
                vec![
                    rail_row("Instructions", token_line(s), false, cx),
                    rail_row(
                        "Bundled",
                        format!(
                            "{} · {}",
                            plural(file_count(s), "file"),
                            format_bytes(bytes)
                        ),
                        false,
                        cx,
                    ),
                ],
                cx,
            ),
        ]
    }

    pub fn dump(&self, cx: &App) -> Value {
        let text = self.text.read(cx);
        json!({
            "path": self.skill.path,
            "name": self.skill.name,
            "scope": super::scope_key(skill_scope(&self.skill)),
            "installed": self.skill.installed,
            "updateAvailable": self.update_available,
            "tab": self.tab.key(),
            "instructions": text.last().map(|t| skill_body(t).trim().to_string()),
            "file": self.picked,
            "code": self.code.as_ref().map(|c| {
                let c = c.read(cx);
                let rows = c
                    .line_height()
                    .map(|h| (c.content_height_f64() / f64::from(f32::from(h))).round());
                json!({ "text": c.value().to_string(), "rows": rows, "height": self.code_height })
            }),
            "menuOpen": self.menu_open,
            "previewing": self.previewing,
            "error": self.preview_error.as_ref().map(|e| &e.message),
            "removing": self.removing.as_ref().map(|r| json!({ "busy": r.busy, "error": r.error.as_ref().map(|e| &e.message) })),
        })
    }
}

fn remove_body(detail: &Entity<SkillDetail>, cx: &App) -> AnyElement {
    let d = detail.read(cx);
    let t = tokens(cx);
    let text = match skill_scope(&d.skill) {
        SkillScope::Project => format!(
            "Deletes its files and links from {}.",
            d.place.name.as_deref().unwrap_or("this project")
        ),
        SkillScope::Global => "Deletes its files and links globally.".to_string(),
    };
    let error = d.removing.as_ref().and_then(|r| r.error.as_ref()).map(|e| {
        let detail = detail.downgrade();
        let dismiss = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = detail.update(cx, |d, cx| {
                if let Some(r) = &mut d.removing {
                    r.error = None;
                }
                cx.notify();
            });
        };
        error_note("skill-remove-error", e, Some(Box::new(dismiss)), cx)
    });
    div()
        .flex()
        .flex_col()
        .gap(zpx(12.0))
        .child(div().typed(Type::Body).text_color(t.ink_dim).child(text))
        .children(error)
        .into_any_element()
}

fn open_remove_dialog(detail: Entity<SkillDetail>, window: &mut Window, cx: &mut App) {
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let (name, busy) = {
            let d = detail.read(cx);
            (
                d.skill.name.clone(),
                d.removing.as_ref().is_some_and(|r| r.busy),
            )
        };
        let cancel = {
            let detail = detail.downgrade();
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let _ = detail.update(cx, |d, cx| {
                    d.removing = None;
                    cx.notify();
                });
            }
        };
        let closed = {
            let detail = detail.downgrade();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = detail.update(cx, |d, cx| {
                    d.removing = None;
                    cx.notify();
                });
            }
        };
        let confirm = {
            let detail = detail.downgrade();
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = detail.update(cx, |d, cx| d.remove(window, cx));
            }
        };
        sized(dialog, Size::Md, window)
            .close_button(false)
            .title(hyprlayer_ui::dialog::title(format!("Remove {name}?")))
            .overlay_closable(!busy)
            .keyboard(!busy)
            .on_close(closed)
            .child(tracked(
                "skill-remove-dialog",
                div().relative().child(remove_body(&detail, cx)),
            ))
            .footer(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .gap(zpx(8.0))
                    .child(
                        Btn::new("skill-remove-cancel", "Cancel")
                            .disabled(busy)
                            .render(cancel, cx),
                    )
                    .child(
                        Btn::new("skill-remove-confirm", "Remove")
                            .danger()
                            .busy(busy)
                            .render(confirm, cx),
                    ),
            )
    });
}

impl Render for SkillDetail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let header = self.render_header(window, cx);
        let files_count = file_count(&self.skill);
        let tabs = vec![
            strip_tab(
                "skill-tab:instructions",
                div().child("Instructions"),
                self.tab == SkillTab::Instructions,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.set_tab(SkillTab::Instructions, cx)))
            .into_any_element(),
            strip_tab(
                "skill-tab:files",
                div()
                    .flex()
                    .gap(zpx(4.0))
                    .child("Files")
                    .child(div().text_color(t.ink_dim).child(files_count.to_string())),
                self.tab == SkillTab::Files,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.set_tab(SkillTab::Files, cx)))
            .into_any_element(),
        ];
        let body = match self.tab {
            SkillTab::Instructions => self.render_instructions(cx),
            SkillTab::Files => self.render_files(window, cx),
        };
        let rail = self.render_rail(cx);
        let id = format!("skill-detail:{}", self.skill.path);
        tracked(
            id,
            div()
                .relative()
                .size_full()
                .font_weight(FontWeight::NORMAL)
                .child(detail_frame(
                    header, tabs, body, rail, &self.wide, window, cx,
                )),
        )
    }
}
