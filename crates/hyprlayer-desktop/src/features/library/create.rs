//! `CreateDocDialog`: New thought's form over `create_doc`; the Library then opens the new doc.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription,
    WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::WindowExt as _;
use hyprlayer_core::docs::vocab::{DocScope, DocType};
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::store::ProjectSource;
use hyprlayer_ui::button::{web_button, Look, Scale};
use hyprlayer_ui::dialog::{sized, title, Size};
use hyprlayer_ui::field::input;
use hyprlayer_ui::icon::{spinner, Size as IconSize};
use hyprlayer_ui::note::dismissible;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::pick;
use hyprlayer_ui::select::{select, Choice, Menus};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::list::field;
use crate::error::UiError;
use crate::features::files::rpc;
use crate::navigation::{Navigation, ShellServices};

/// What the form holds once its inputs are read.
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    pub title: String,
    pub doc_type: DocType,
    pub scope: DocScope,
    /// The git project's repo path; `None` when none is mapped.
    pub project: Option<String>,
    pub ticket: String,
    pub tags: String,
}

/// Why Create stays disabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    Title,
    Project,
}

impl Invalid {
    fn key(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Project => "project",
        }
    }
}

/// `parseTagsInput`.
fn tags(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// `canSubmit`, and what `submit` sends; `date` is the UTC day, as `toISOString` gives it.
pub fn request(form: &Form, date: String) -> Result<CreateDocumentRequest, Invalid> {
    let title = form.title.trim();
    if title.is_empty() {
        return Err(Invalid::Title);
    }
    let project = match (form.scope, &form.project) {
        (DocScope::Global, _) => None,
        (_, Some(path)) => Some(path.clone()),
        (_, None) => return Err(Invalid::Project),
    };
    Ok(CreateDocumentRequest {
        project_repo_path: project,
        scope: form.scope.as_str().into(),
        doc_type: form.doc_type.as_str().into(),
        title: title.into(),
        date,
        ticket: Some(form.ticket.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_string),
        tags: tags(&form.tags),
    })
}

#[derive(Clone, Debug)]
enum Phase {
    Idle,
    Creating,
    Failed(UiError),
}

pub struct CreateDoc {
    nav: WeakEntity<Navigation>,
    services: ShellServices,
    title: Entity<InputState>,
    ticket: Entity<InputState>,
    tags: Entity<InputState>,
    doc_type: DocType,
    scope: DocScope,
    project: Option<String>,
    /// Git projects as (repo path, mapped name).
    projects: Vec<(String, String)>,
    menus: Entity<Menus>,
    phase: Phase,
    _subscriptions: Vec<Subscription>,
}

impl CreateDoc {
    fn new(
        nav: WeakEntity<Navigation>,
        projects: Vec<ProjectView>,
        initial: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let (title, ticket, tags) = (
            field("", window, cx),
            field("ENG-1234", window, cx),
            field("refactor, ipc, phase-1", window, cx),
        );
        let submit_on_enter = |input: &Entity<InputState>, cx: &mut Context<Self>| {
            cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            )
        };
        let subscriptions = vec![
            submit_on_enter(&title, cx),
            submit_on_enter(&ticket, cx),
            submit_on_enter(&tags, cx),
        ];
        let git: Vec<ProjectView> = projects
            .into_iter()
            .filter(|p| p.source != ProjectSource::Folder)
            .collect();
        let project = git
            .iter()
            .find(|p| initial.as_deref() == Some(p.thoughts_project.as_str()))
            .or(git.first())
            .map(|p| p.path.clone());
        let projects = git.into_iter().map(|p| (p.path, p.mapped_name)).collect();
        Self {
            nav,
            services: cx.global::<ShellServices>().clone(),
            title,
            ticket,
            tags,
            doc_type: DocType::Note,
            scope: DocScope::User,
            project,
            projects,
            menus: cx.new(|_| Menus::default()),
            phase: Phase::Idle,
            _subscriptions: subscriptions,
        }
    }

    fn form(&self, cx: &App) -> Form {
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        Form {
            title: text(&self.title),
            doc_type: self.doc_type,
            scope: self.scope,
            project: self.project.clone(),
            ticket: text(&self.ticket),
            tags: text(&self.tags),
        }
    }

    fn creating(&self) -> bool {
        matches!(self.phase, Phase::Creating)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let Some(req) = request(&self.form(cx), date)
            .ok()
            .filter(|_| !self.creating())
        else {
            return;
        };
        self.phase = Phase::Creating;
        cx.notify();
        rpc(
            self,
            &self.services.clone(),
            move |c| async move { c.create_doc(req).await },
            |this, result, window, cx| {
                match result {
                    Ok(meta) => {
                        this.phase = Phase::Idle;
                        window.close_dialog(cx);
                        let _ = this
                            .nav
                            .update(cx, |n, cx| n.show_doc(meta.id, None, window, cx));
                    }
                    Err(e) => this.phase = Phase::Failed(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub fn dump(&self, cx: &App) -> Value {
        let form = self.form(cx);
        json!({
            "title": form.title,
            "docType": form.doc_type.as_str(),
            "scope": form.scope.as_str(),
            "project": form.project,
            "ticket": form.ticket,
            "tags": form.tags,
            "projects": self.projects.iter().map(|(path, label)| json!({ "path": path, "label": label })).collect::<Vec<_>>(),
            "invalid": request(&form, String::new()).err().map(Invalid::key),
            "creating": self.creating(),
            "error": match &self.phase {
                Phase::Failed(e) => json!({ "code": e.code, "message": e.message, "remedy": e.remedy }),
                _ => Value::Null,
            },
        })
    }

    fn text_field(
        &self,
        id: &'static str,
        label: &'static str,
        state: &Entity<InputState>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        field(
            label,
            tracked(
                id,
                div().relative().w_full().child(input(state, window, cx)),
            ),
            tokens(cx),
        )
        .into_any_element()
    }

    fn choose(
        &self,
        id: &'static str,
        value: &str,
        choices: Vec<Choice>,
        set: impl Fn(&mut Self, &str) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        let set = Rc::new(set);
        select(
            id,
            value,
            choices,
            false,
            &self.menus,
            pick(move |v, _, cx| {
                let set = set.clone();
                let _ = this.update(cx, |this, cx| {
                    set(this, v);
                    cx.notify();
                });
            }),
            cx,
        )
        .w_full()
        .into_any_element()
    }
}

impl Render for CreateDoc {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let form = self.form(cx);
        let can_submit = request(&form, String::new()).is_ok() && !self.creating();
        let types = DocType::ALL
            .iter()
            .map(|d| Choice::new(d.as_str(), d.as_str()))
            .collect();
        let scopes = DocScope::ALL
            .iter()
            .map(|s| Choice::new(s.as_str(), s.as_str()))
            .collect();
        let doc_type = self.choose(
            "create-doc-type",
            self.doc_type.as_str(),
            types,
            |this, v| this.doc_type = DocType::try_parse(v).unwrap_or(this.doc_type),
            cx,
        );
        let scope = self.choose(
            "create-doc-scope",
            self.scope.as_str(),
            scopes,
            |this, v| this.scope = DocScope::try_parse(v).unwrap_or(this.scope),
            cx,
        );
        let project = (self.scope != DocScope::Global).then(|| {
            let choices = match self.projects.is_empty() {
                true => vec![Choice::new("", "No projects mapped")],
                false => self
                    .projects
                    .iter()
                    .map(|(path, label)| Choice::new(path.clone(), label.clone()))
                    .collect(),
            };
            let warning = self.projects.is_empty().then(|| {
                tracked(
                    "create-doc-no-projects",
                    div()
                        .relative()
                        .mt(zpx(4.0))
                        .typed(Type::Ui)
                        .text_color(t.warn_ink)
                        .child("Add a project first, or pick the global scope."),
                )
            });
            let value = self.project.clone().unwrap_or_default();
            field(
                "Project",
                div()
                    .child(self.choose(
                        "create-doc-project",
                        &value,
                        choices,
                        |this, v| this.project = (!v.is_empty()).then(|| v.to_string()),
                        cx,
                    ))
                    .children(warning),
                t,
            )
        });
        let error = match &self.phase {
            Phase::Failed(e) => Some(tracked(
                "create-doc-error",
                dismissible(
                    "create-doc-error-dismiss",
                    e.message.clone(),
                    e.remedy.clone(),
                    cx.listener(|this, _, _, cx| {
                        this.phase = Phase::Idle;
                        cx.notify();
                    }),
                    cx,
                ),
            )),
            _ => None,
        };
        let fade = |c: gpui::Hsla| t.panel.blend(c.opacity(0.5));
        let create = web_button("create-doc-submit", "Create", Look::Primary, Scale::Md, cx)
            .when(self.creating(), |b| {
                b.child(spinner(IconSize::Sm, t.accent_ink))
            })
            // `disabled:opacity-50` fades the button as one layer, so the fill blends over the panel.
            .when(!can_submit, |b| {
                b.bg(fade(t.accent))
                    .border_color(fade(t.accent))
                    .text_color(fade(t.accent_ink))
                    .cursor_default()
            })
            .when(can_submit, |b| {
                b.on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
            });
        tracked(
            "create-doc",
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(self.text_field("create-doc-title", "Title", &self.title, window, cx))
                .child(
                    div()
                        .flex()
                        .gap(zpx(12.0))
                        .child(div().flex_1().min_w_0().child(field("Type", doc_type, t)))
                        .child(div().flex_1().min_w_0().child(field("Scope", scope, t))),
                )
                .children(project)
                .child(self.text_field("create-doc-ticket", "Ticket", &self.ticket, window, cx))
                .child(self.text_field("create-doc-tags", "Tags", &self.tags, window, cx))
                .children(error)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .pt(zpx(4.0))
                        .child(tracked(
                            "create-doc-cancel",
                            web_button("create-doc-cancel", "Cancel", Look::Ghost, Scale::Md, cx)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ))
                        .child(tracked("create-doc-submit", create)),
                ),
        )
    }
}

impl Navigation {
    /// `doc.new` and New thought: the dialog, its project defaulting to the Library's scope.
    pub fn new_doc(
        &mut self,
        initial: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let projects = self.projects(cx).map(<[_]>::to_vec).unwrap_or_default();
        let nav = cx.weak_entity();
        let form = cx.new(|cx| CreateDoc::new(nav, projects, initial, window, cx));
        self.library.create = Some(form.downgrade());
        let first = Rc::new(Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                form.read(cx)
                    .title
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            }
            sized(dialog, Size::Md, window)
                .title(title("New thought"))
                .child(form.clone())
        });
    }
}
