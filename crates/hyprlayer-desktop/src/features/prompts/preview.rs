//! `PromptPreview.tsx` and `PromptRunInfo.tsx`: the selected prompt resolved against a chosen
//! workstream, and what running it asks for.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_server::rpc::PromptContext;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::library::{Menu, PromptLibrary, Selected};
use super::model::{
    body_has_vars, default_preview_target, effective_builtin_body, effective_custom_body,
    is_builtin_modified, preview_args, preview_candidates, prompt_inputs, resolve_body, slug,
    used_vars, worktree_status_line, BuiltinId,
};
use super::parts::{card, code_chip, menu, menu_item};
use crate::events::Topic;
use crate::query::{fetch, Query};

type ContextQuery = Entity<Query<String, PromptContext>>;

#[derive(Default)]
pub struct Preview {
    /// The workstream picked in the card; the default follows the scope.
    pub target: Option<String>,
    query: Option<(String, ContextQuery, Subscription)>,
    shown: Value,
}

impl Preview {
    pub fn dump(&self) -> Value {
        self.shown.clone()
    }
}

impl PromptLibrary {
    fn context_query(&mut self, workstream: &str, cx: &mut Context<Self>) -> ContextQuery {
        if let Some((id, q, _)) = &self.preview.query {
            if id == workstream {
                return q.clone();
            }
        }
        let q =
            self.services.query(
                workstream.to_string(),
                &[Topic::Workstreams],
                fetch(|c: Arc<RpcClient>, id: String| async move {
                    c.workstream_prompt_context(id).await
                }),
                cx,
            );
        let watch = cx.observe(&q, |_, _, cx| cx.notify());
        self.preview.query = Some((workstream.to_string(), q.clone(), watch));
        q
    }

    pub(super) fn render_preview(
        &mut self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let all = self.services.workstreams.read(cx).last().cloned();
        let loading_list = all.is_none();
        let views = all.unwrap_or_default();
        let candidates = preview_candidates(&views);
        let view = candidates
            .iter()
            .find(|v| Some(&v.item.id) == self.preview.target.as_ref())
            .copied()
            .or_else(|| default_preview_target(&candidates, self.scope.as_deref()))
            .cloned();
        let selection = self.selection(settings);
        let prompt = self.selected_prompt(settings);
        let project = view.as_ref().map(|v| v.item.project_path.clone());
        let body = match (&selection, &prompt) {
            (Selected::Custom(_), Some(p)) => {
                effective_custom_body(p, project.as_deref()).to_string()
            }
            (Selected::Builtin(id), _) => effective_builtin_body(settings, *id).to_string(),
            _ => String::new(),
        };
        let ctx = match (&view, body_has_vars(&body)) {
            (Some(v), true) => Some(self.context_query(&v.item.id, cx)),
            _ => None,
        };
        let (resolved, ctx_loading, ctx_error) = match &ctx {
            Some(q) => {
                let q = q.read(cx);
                (q.last().cloned(), !q.settled(), q.error().cloned())
            }
            None => (None, false, None),
        };
        let text = resolve_body(&body, resolved.as_ref(), &preview_args(&body));
        let uses_override = matches!(selection, Selected::Custom(_))
            && prompt
                .as_ref()
                .zip(project.as_ref())
                .is_some_and(|(p, path)| p.overrides.contains_key(path));
        let stock_commit = selection == Selected::Builtin(BuiltinId::Commit)
            && !is_builtin_modified(settings, BuiltinId::Commit);
        let status = view.as_ref().map(|v| {
            let line = worktree_status_line(v);
            if uses_override {
                format!("{line} · Uses project override")
            } else {
                line
            }
        });
        self.preview.shown = json!({
            "target": view.as_ref().map(|v| (self.project_name(&v.item.project_path, cx), v.item.branch.clone())),
            "text": view.as_ref().map(|_| text.clone()),
            "status": status,
            "loading": loading_list || ctx_loading,
        });
        let picker = view.as_ref().map(|v| {
            let title = format!(
                "How it resolves in {} · {}",
                self.project_name(&v.item.project_path, cx),
                v.item.branch
            );
            let items: Vec<AnyElement> = candidates
                .iter()
                .map(|c| {
                    let id = format!("prompt-preview:{}", c.item.id);
                    let ws = c.item.id.clone();
                    tracked(
                        id.clone(),
                        menu_item(id, cx)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.preview.target = Some(ws.clone());
                                this.close_menu(cx);
                            }))
                            .child(format!(
                                "{} · {}",
                                self.project_name(&c.item.project_path, cx),
                                c.item.branch
                            )),
                    )
                    .into_any_element()
                })
                .collect();
            let open = self.menu == Some(Menu::PreviewTarget);
            let this = cx.weak_entity();
            div()
                .relative()
                .min_w_0()
                .flex()
                .flex_col()
                .child(tracked(
                    "prompt-preview:target",
                    div()
                        .id("prompt-preview:target")
                        .relative()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.menu = if this.menu == Some(Menu::PreviewTarget) {
                                None
                            } else {
                                Some(Menu::PreviewTarget)
                            };
                            cx.notify();
                        }))
                        .child(div().min_w_0().truncate().child(title))
                        .child(icon(Key::ChevronDown, Size::Xs)),
                ))
                .when(open, |el| {
                    el.child(menu(
                        "prompt-preview-menu",
                        224.0,
                        items,
                        move |_, cx| {
                            let _ = this.update(cx, |this, cx| this.close_menu(cx));
                        },
                        window,
                        cx,
                    ))
                })
        });
        let loading = (loading_list || ctx_loading).then(|| {
            div()
                .ml_auto()
                .text_color(t.ink_dim)
                .child(icon(Key::Loading, Size::Sm))
        });
        let content = match &view {
            Some(_) => div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .children(ctx_error.map(|e| {
                    div()
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(t.bad.opacity(0.3))
                        .bg(t.bad.opacity(0.1))
                        .p(px(12.0))
                        .typed(Type::Body)
                        .text_color(t.bad)
                        .child(e.message)
                }))
                .child(tracked(
                    "prompt-preview:text",
                    div()
                        .id("prompt-preview:text")
                        .relative()
                        .max_h(px(320.0))
                        .overflow_y_scroll()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(px(12.0))
                        .py(px(10.0))
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .child(text),
                ))
                .child(
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(status.unwrap_or_default()),
                )
                .into_any_element(),
            None if loading_list => div().into_any_element(),
            None => div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .p(px(48.0))
                .typed(Type::Title)
                .text_color(t.ink)
                .child("No active workstreams")
                .into_any_element(),
        };
        let callout = stock_commit.then(|| {
            div()
                .mt(px(12.0))
                .flex()
                .gap(px(10.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(t.info.opacity(0.3))
                .bg(t.info.opacity(0.08))
                .p(px(12.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(
                    div()
                        .flex_none()
                        .pt(px(1.0))
                        .text_color(t.info)
                        .child(icon(Key::Info, Size::Sm)),
                )
                .child("Codex and OpenCode sessions use their own stock commit prompt.")
        });
        tracked(
            "prompt-preview",
            card(cx)
                .relative()
                .child(
                    div()
                        .mb(px(12.0))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .typed(Type::Body)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("Preview"),
                        )
                        .children(picker)
                        .children(loading),
                )
                .child(content)
                .children(callout),
        )
        .into_any_element()
    }

    pub(super) fn render_run_info(&self, settings: &AppSettings, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let selection = self.selection(settings);
        let builtin = match selection {
            Selected::Builtin(id) => Some(id.def().name),
            Selected::Custom(_) => None,
        };
        let body = self.body.read(cx).value().to_string();
        let name = match builtin {
            Some(name) => name.to_string(),
            None => self.name.read(cx).value().to_string(),
        };
        let slugged = slug(&name);
        let inputs = if builtin.is_some() {
            Vec::new()
        } else {
            prompt_inputs(&body)
        };
        let vars = used_vars(&body);
        let text = |s: String| div().child(s);
        let lines = match builtin {
            Some(name) => div().child(text(format!("Runs as the {name} stage — no inputs."))),
            None if !inputs.is_empty() => div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(text(
                    "Hyprlayer asks for each input once, then sends the prompt.".into(),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .children(inputs.iter().map(|i| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .w(px(160.0))
                                        .flex_none()
                                        .truncate()
                                        .typed(Type::Body)
                                        .text_color(t.ink)
                                        .child(i.shown_label().to_string()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .rounded(px(3.0))
                                        .border_1()
                                        .border_color(t.edge)
                                        .bg(t.panel_2)
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .opacity(0.5)
                                        .typed(Type::Body)
                                        .text_color(t.ink_dim.opacity(0.7))
                                        .child(i.shown_label().to_string()),
                                )
                        })),
                )
                .when(inputs.len() == 1, |el| {
                    el.child(text(format!("Text typed after /{slugged} fills it.")))
                }),
            None => div().child(text(format!(
                "Sends immediately. Text typed after /{slugged} is appended."
            ))),
        };
        let filled = (!vars.is_empty()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child("Filled from the workstream")
                .children(vars.iter().map(|v| code_chip(v.token, t.brand)))
        });
        tracked(
            "prompt-run-info",
            card(cx)
                .relative()
                .child(
                    div()
                        .mb(px(12.0))
                        .typed(Type::Body)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child("When it runs"),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(lines)
                        .children(filled),
                ),
        )
        .into_any_element()
    }
}
