use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div,
};
use hyprlayer_client::setup::{
    self, ConflictAction, InstallItem, agent_has_installer, cli_ready_for_linking,
    default_conflict_action, edited_agent_paths, harness_kind, install_plan, tool_link, tool_name,
    unsettled_conflicts,
};
use hyprlayer_core::agent_bundle::{AgentConflict, ConflictKind};
use hyprlayer_core::hyprcli::SETUP_CLI;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState};
use hyprlayer_core::runtime::settings_service::{CliInstallMethod, CliInstallMethodId};
use hyprlayer_core::runtime::setup::{AgentStatus, SetupStatus};
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::checkbox::checkbox;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::view::{
    Shell, button, card, check_dot, empty_dot, error_note, failed_dot, primary_action, spinner,
    terminal_box,
};
use super::{InstallFailure, Onboarding};
use crate::format::{harness_brand, plural};

fn method_key(id: CliInstallMethodId) -> String {
    format!("{id:?}").to_lowercase()
}

fn version_text(version: Option<&str>) -> String {
    match version {
        Some(v) if v.starts_with('v') => v.to_string(),
        Some(v) => format!("v{v}"),
        None => "Installed".into(),
    }
}

fn conflict_icon(kind: ConflictKind) -> Key {
    match kind {
        ConflictKind::Folder => Key::Folder,
        ConflictKind::Link => Key::LinkDoc,
        ConflictKind::File => Key::File,
    }
}

fn display_conflict_path(path: &str) -> String {
    let Some(home) = std::env::home_dir() else {
        return path.to_string();
    };
    let home_str = home.to_string_lossy();
    let trimmed = home_str.trim_end_matches(['/', '\\']);
    if let Some(rest) = path.strip_prefix(trimmed)
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\'))
    {
        return format!("~{rest}");
    }
    path.to_string()
}

impl Onboarding {
    pub(super) fn clis_step(&self, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        if self.cli_updating {
            return Shell {
                title: "Install the CLIs",
                body: card(t)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(zpx(8.0))
                    .py(zpx(48.0))
                    .typed(Type::Body)
                    .text_color(t.ink_dim)
                    .child(spinner(t))
                    .child("Updating the Hyprlayer CLI…")
                    .into_any_element(),
                back: false,
                next: Some((false, "Next")),
                footer: None,
                show_hint: false,
            };
        }
        let Some(status) = self.status.clone() else {
            let body = match &self.status_error {
                Some(err) => card(t)
                    .gap(zpx(12.0))
                    .child(error_note(err, None, t))
                    .child(
                        div().flex().child(tracked(
                            "setup-status-retry",
                            primary_action("setup-status-retry", true, 32.0, cx)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.refresh_status(window, cx);
                                }))
                                .child("Try again"),
                        )),
                    )
                    .into_any_element(),
                None => card(t)
                    .items_center()
                    .justify_center()
                    .py(zpx(48.0))
                    .child(spinner(t))
                    .into_any_element(),
            };
            return Shell {
                title: "Install the CLIs",
                body,
                back: false,
                next: Some((false, "Next")),
                footer: None,
                show_hint: false,
            };
        };

        let cli_methods = self
            .clis
            .cli_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let tool_methods = self
            .clis
            .tool_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let can_tools = self.can_install_tools(cx);
        let plan = install_plan(
            &status,
            &self.clis.ticked,
            &cli_methods,
            &tool_methods,
            can_tools,
        );
        let installing = self.clis.installing();
        let conflicts = unsettled_conflicts(&status);
        let methods_loading = self.clis.methods_loading;
        let has_methods_error = !methods_loading
            && (matches!(self.clis.cli_methods, Some(Err(_)))
                || matches!(self.clis.tool_methods, Some(Err(_))));
        let has_bottom_box = !conflicts.is_empty()
            || self.clis.backup_notice.is_some()
            || has_methods_error
            || status.agents_error.is_some()
            || self.clis.link_error.is_some()
            || self.clis.unchecked_error.is_some()
            || !self.clis.edited_paths.is_empty()
            || self.clis.terminal.is_some()
            || self
                .clis
                .failures
                .iter()
                .any(|f| !matches!(f.kind, BinaryKind::Hyprlayer | BinaryKind::Git));

        let can_next = self.can_continue(cx);
        let header = self.render_clis_header(&plan, installing, !can_next, t, cx);
        let cli_row = self.render_required_row(
            BinaryKind::Hyprlayer,
            &status.cli.binary.state,
            status.cli.binary.version.as_deref(),
            status
                .cli
                .update
                .as_ref()
                .map(|u| (u.version.as_str(), u.required)),
            &plan.per_tool,
            installing,
            t,
            cx,
        );
        let cli_error = self.render_tool_failure(BinaryKind::Hyprlayer, t, cx);
        let git_row = self.render_required_row(
            BinaryKind::Git,
            &status.git.binary.state,
            status.git.binary.version.as_deref(),
            None,
            &plan.per_tool,
            installing,
            t,
            cx,
        );
        let git_error = self.render_tool_failure(BinaryKind::Git, t, cx);

        let agent_rows: Vec<AnyElement> = status
            .agents
            .iter()
            .map(|agent| {
                let has_installer = agent_has_installer(
                    harness_kind(agent.harness),
                    &cli_methods,
                    &tool_methods,
                    can_tools,
                );
                self.render_agent_row(agent, &status, has_installer, installing, t, cx)
                    .into_any_element()
            })
            .collect();

        let agent_errors: Vec<AnyElement> = setup::AGENT_ORDER
            .into_iter()
            .filter_map(|h| self.render_tool_failure(harness_kind(h), t, cx))
            .map(IntoElement::into_any_element)
            .collect();

        let main_card = card(t)
            .when(!has_bottom_box, |el| el.pb(zpx(6.0)))
            .child(header)
            .child(cli_row)
            .children(cli_error)
            .child(git_row)
            .children(git_error)
            .child(
                div()
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink_dim)
                    .pt(zpx(10.0))
                    .pb(zpx(6.0))
                    .child("AI agents"),
            )
            .children(agent_rows)
            .children(agent_errors)
            .children(self.render_terminal_section(t, cx))
            .children(self.render_methods_error(t, cx))
            .children(self.render_agents_error(&status, t, cx))
            .children(self.render_unchecked_error(t, cx))
            .children(self.render_link_error(t, cx))
            .children(self.render_edited_box(t, cx))
            .children(self.render_conflicts_box(&conflicts, &status, t, cx))
            .children(
                conflicts
                    .is_empty()
                    .then(|| self.render_backup_notice(t, cx))
                    .flatten(),
            );

        let manual_card = (!installing && !plan.manual.is_empty())
            .then(|| self.render_manual_card(&plan.manual, t, cx));

        let can_next = self.can_continue(cx);
        Shell {
            title: "Install the CLIs",
            body: div()
                .flex()
                .flex_col()
                .gap(zpx(10.0))
                .child(main_card)
                .children(manual_card)
                .into_any_element(),
            back: false,
            next: Some((can_next, "Next")),
            footer: None,
            show_hint: can_next,
        }
    }

    fn render_clis_header(
        &self,
        plan: &setup::InstallPlan,
        installing: bool,
        slanted: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(12.0))
            .min_h(zpx(44.0))
            .pb(zpx(10.0));

        if installing {
            let heading = match self
                .clis
                .active_manager
                .as_ref()
                .map(|(_, label)| label.as_str())
                .or_else(|| self.clis.terminal.as_ref().map(|(l, _)| l.as_str()))
            {
                Some(label) => {
                    let verb = if matches!(self.clis.current, Some(InstallItem::CliUpdate))
                        && self.clis.queue.is_empty()
                    {
                        "Updating"
                    } else {
                        "Installing"
                    };
                    format!("{verb} with {label}…")
                }
                None => "Updating Hyprlayer CLI…".into(),
            };
            return row.child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(heading),
            );
        }

        let self_update_ready = plan.can_self_update_cli
            && !self.clis.methods_loading
            && self.clis.cli_methods.is_some();
        let heading = if plan.update_only && self_update_ready {
            "Update Hyprlayer CLI"
        } else if plan.update_only {
            "Update with a package manager"
        } else {
            "Install with a package manager"
        };
        row = row
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(heading),
            )
            .child(div().flex_1());

        if (self.clis.failed_method.is_some() || self.clis.failed_self_update)
            && !self.clis.failures.is_empty()
        {
            let el: AnyElement = if slanted {
                tracked(
                    "setup-install-retry",
                    primary_action("setup-install-retry", true, 34.0, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.retry_failed_installs(window, cx);
                        }))
                        .child("Try again"),
                )
                .into_any_element()
            } else {
                tracked(
                    "setup-install-retry",
                    button("setup-install-retry", false, true, Ground::Panel, t)
                        .h(zpx(34.0))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.retry_failed_installs(window, cx);
                        }))
                        .child("Try again"),
                )
                .into_any_element()
            };
            return row.child(el);
        }

        if !plan.batch_managers.is_empty() {
            let buttons = plan.batch_managers.iter().enumerate().map(|(ix, m)| {
                let id = format!("setup-install:{}", method_key(m.id));
                let label = if plan.update_only {
                    format!("Update with {}", m.label)
                } else {
                    format!("Install with {}", m.label)
                };
                let method = m.clone();
                let enabled = plan.can_install;
                if slanted && ix == 0 {
                    tracked(
                        id.clone(),
                        primary_action(SharedString::from(id), enabled, 34.0, cx)
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_batch_install(method.clone(), window, cx);
                                }))
                            })
                            .child(label),
                    )
                    .into_any_element()
                } else {
                    tracked(
                        id.clone(),
                        button(SharedString::from(id), false, enabled, Ground::Panel, t)
                            .h(zpx(34.0))
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_batch_install(method.clone(), window, cx);
                                }))
                            })
                            .child(label),
                    )
                    .into_any_element()
                }
            });
            row = row.child(div().flex().flex_wrap().gap(zpx(8.0)).children(buttons));
        } else if self_update_ready {
            let el: AnyElement = if slanted {
                tracked(
                    "setup-cli-self-update",
                    primary_action("setup-cli-self-update", true, 34.0, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_cli_self_update(window, cx);
                        }))
                        .child("Update Hyprlayer CLI"),
                )
                .into_any_element()
            } else {
                tracked(
                    "setup-cli-self-update",
                    button("setup-cli-self-update", false, true, Ground::Panel, t)
                        .h(zpx(34.0))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_cli_self_update(window, cx);
                        }))
                        .child("Update Hyprlayer CLI"),
                )
                .into_any_element()
            };
            row = row.child(el);
        }
        row
    }

    #[allow(clippy::too_many_arguments)]
    fn render_required_row(
        &self,
        kind: BinaryKind,
        state: &BinaryState,
        version: Option<&str>,
        update: Option<(&str, bool)>,
        per_tool: &[(BinaryKind, Vec<CliInstallMethod>)],
        installing: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_current = self.clis.current.is_some_and(|i| i.kind() == kind);
        let is_queued = self.clis.queue.iter().any(|i| i.kind() == kind);
        let has_failed = self.clis.failures.iter().any(|f| f.kind == kind);

        let indicator: AnyElement = if is_current {
            spinner(t).into_any_element()
        } else if has_failed {
            failed_dot(t).into_any_element()
        } else if *state == BinaryState::Ok && update.is_some() {
            div()
                .size(zpx(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.warn_ink)
                .child(icon(Key::Warning, IconSize::Sm))
                .into_any_element()
        } else if *state == BinaryState::Ok {
            check_dot(t).into_any_element()
        } else {
            empty_dot(t).into_any_element()
        };

        let right: AnyElement = if is_current {
            if self.clis.apple_poll.is_some() && kind == BinaryKind::Git {
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child("Waiting for Apple's installer…"),
                    )
                    .child(tracked(
                        "setup-apple-cancel",
                        button("setup-apple-cancel", false, true, Ground::Panel, t)
                            .h(zpx(26.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_apple_tools_wait(window, cx);
                            }))
                            .child("Cancel"),
                    ))
                    .into_any_element()
            } else {
                let status_text = if self.clis.terminal.is_some() {
                    "Waiting for your password"
                } else if kind == BinaryKind::Git && self.is_windows_server(cx) {
                    "Windows is asking for permission"
                } else if matches!(self.clis.current, Some(InstallItem::CliUpdate)) {
                    "Updating…"
                } else {
                    "Installing…"
                };
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(status_text)
                    .into_any_element()
            }
        } else if is_queued {
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("Waiting")
                .into_any_element()
        } else if *state == BinaryState::Ok {
            if let Some((target, required)) = update {
                let text = if required {
                    format!("{}, needs v{target}", version_text(version))
                } else {
                    format!("{}, v{target} available", version_text(version))
                };
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(text)
                    .into_any_element()
            } else {
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(version_text(version))
                    .into_any_element()
            }
        } else {
            let tool_buttons = per_tool
                .iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, ms)| ms.as_slice())
                .unwrap_or(&[]);
            if !installing && !tool_buttons.is_empty() {
                let buttons = tool_buttons.iter().map(|m| {
                    let id = format!("setup-install:{}:{}", kind.command_name(), method_key(m.id));
                    let method = m.clone();
                    tracked(
                        id.clone(),
                        button(SharedString::from(id), true, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_single_install(kind, method.clone(), window, cx);
                            }))
                            .child(format!("Install with {}", m.label)),
                    )
                });
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .children(buttons)
                    .into_any_element()
            } else {
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Not installed")
                    .into_any_element()
            }
        };

        div()
            .flex()
            .items_center()
            .gap(zpx(12.0))
            .min_h(zpx(36.0))
            .border_t_1()
            .border_color(t.edge_2)
            .child(indicator)
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(tool_name(kind)),
            )
            .child(div().flex_1())
            .child(right)
    }

    fn render_agent_row(
        &self,
        agent: &AgentStatus,
        status: &SetupStatus,
        has_installer: bool,
        installing: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = harness_kind(agent.harness);
        let is_current = self.clis.current.is_some_and(|i| i.kind() == kind);
        let is_queued = self.clis.queue.iter().any(|i| i.kind() == kind);
        let has_failed = self.clis.failures.iter().any(|f| f.kind == kind);
        let ticked = self.clis.ticked.contains(&kind);
        let is_missing = agent.binary.state == BinaryState::Missing;
        let checkable = is_missing && has_installer && !is_current && !is_queued && !has_failed;
        let conflict_count = agent.conflicts.iter().filter(|c| !c.kept).count();

        let left: AnyElement = if is_current {
            spinner(t).into_any_element()
        } else if has_failed {
            failed_dot(t).into_any_element()
        } else if is_queued {
            empty_dot(t).into_any_element()
        } else if agent.binary.state == BinaryState::Ok {
            check_dot(t).into_any_element()
        } else if matches!(agent.binary.state, BinaryState::TooOld { .. }) {
            div()
                .size(zpx(18.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.warn_ink)
                .child(icon(Key::Warning, IconSize::Sm))
                .into_any_element()
        } else if has_installer {
            div()
                .px(zpx(1.0))
                .when(installing, |el| el.opacity(0.5))
                .child(checkbox(ticked, 16.0, cx))
                .into_any_element()
        } else {
            empty_dot(t).into_any_element()
        };

        let link = tool_link(kind);
        let right: AnyElement = if is_current {
            let text = if self.clis.terminal.is_some() {
                "Waiting for your password"
            } else {
                "Installing…"
            };
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(text)
                .into_any_element()
        } else if is_queued {
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("Waiting")
                .into_any_element()
        } else if is_missing {
            if has_installer || self.clis.methods_loading {
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Not installed")
                    .into_any_element()
            } else {
                let id = format!("setup-agent-get:{}", agent.harness.as_str());
                let url = link.url.to_string();
                tracked(
                    id.clone(),
                    button(SharedString::from(id), false, true, Ground::Panel, t)
                        .h(zpx(26.0))
                        .py_0()
                        .typed(Type::Ui)
                        .on_click(move |_, _, cx| {
                            crate::effects::open_link(url.clone(), cx);
                        })
                        .child("Get")
                        .child(icon(Key::External, IconSize::Xs)),
                )
                .into_any_element()
            }
        } else if matches!(agent.binary.state, BinaryState::TooOld { .. }) {
            let id = format!("setup-agent-update:{}", agent.harness.as_str());
            let url = link.url.to_string();
            div()
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(version_text(agent.binary.version.as_deref())),
                )
                .child(tracked(
                    id.clone(),
                    button(SharedString::from(id), false, true, Ground::Panel, t)
                        .h(zpx(26.0))
                        .py_0()
                        .typed(Type::Ui)
                        .on_click(move |_, _, cx| {
                            crate::effects::open_link(url.clone(), cx);
                        })
                        .child("Get update")
                        .child(icon(Key::External, IconSize::Xs)),
                ))
                .into_any_element()
        } else {
            let has_edited = !edited_agent_paths(status).is_empty();
            let link_badge: Option<AnyElement> =
                if !cli_ready_for_linking(status) || status.agents_error.is_some() || has_edited {
                    None
                } else if conflict_count > 0 {
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.warn_ink)
                            .child(icon(Key::Warning, IconSize::Sm))
                            .child(plural(conflict_count, "conflict"))
                            .into_any_element(),
                    )
                } else if agent.linked {
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(6.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_2)
                            .child(
                                div()
                                    .text_color(t.ink_dim)
                                    .child(icon(Key::LinkDoc, IconSize::Sm)),
                            )
                            .child("Linked")
                            .into_any_element(),
                    )
                } else if self.clis.linking {
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(6.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(spinner(t))
                            .child("Linking…")
                            .into_any_element(),
                    )
                } else {
                    None
                };
            div()
                .flex()
                .items_center()
                .gap(zpx(12.0))
                .child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(version_text(agent.binary.version.as_deref())),
                )
                .children(link_badge)
                .into_any_element()
        };

        let row_id = format!("setup-agent:{}", agent.harness.as_str());
        let row = div()
            .id(SharedString::from(row_id.clone()))
            .relative()
            .flex()
            .items_center()
            .gap(zpx(12.0))
            .min_h(zpx(36.0))
            .border_t_1()
            .border_color(t.edge_2)
            .when(checkable && !installing, |el| {
                el.cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |s| s.bg(t.accent_soft))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_agent(kind, cx);
                    }))
            })
            .child(left)
            .child(
                div()
                    .flex_none()
                    .text_color(if is_missing && installing {
                        t.ink_dim
                    } else {
                        t.ink
                    })
                    .child(mark(harness_brand(agent.harness.as_str()), IconSize::Sm)),
            )
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if is_missing && installing {
                        t.ink_dim
                    } else {
                        t.ink
                    })
                    .child(tool_name(kind)),
            )
            .child(div().flex_1())
            .child(right);
        div().child(tracked(row_id, row))
    }

    fn render_tool_failure(
        &self,
        kind: BinaryKind,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (idx, failure) = self
            .clis
            .failures
            .iter()
            .enumerate()
            .find(|(_, f)| f.kind == kind)?;
        Some(self.render_failure_block(idx, failure, t, cx))
    }

    fn render_failure_block(
        &self,
        idx: usize,
        failure: &InstallFailure,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let link = tool_link(failure.kind);
        let url = link.url.to_string();
        let output_id = format!("setup-failure-output:{}", failure.kind.command_name());
        let link_id = format!("setup-failure-link:{}", failure.kind.command_name());
        let verb = if failure.is_update {
            "update"
        } else {
            "install"
        };
        let headline = format!(
            "{} couldn't {verb} {}.",
            failure.manager,
            tool_name(failure.kind)
        );
        div()
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .pb(zpx(12.0))
            .child(
                div()
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_color(t.bad.opacity(0.3))
                    .bg(t.bad.opacity(0.08))
                    .p(zpx(12.0))
                    .flex()
                    .items_start()
                    .gap(zpx(10.0))
                    .child(failed_dot(t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(zpx(4.0))
                            .child(
                                div()
                                    .typed(Type::Body)
                                    .text_color(t.bad_ink)
                                    .child(headline),
                            )
                            .child(
                                div()
                                    .typed(Type::Body)
                                    .text_color(t.ink_dim)
                                    .child(failure.message.clone()),
                            ),
                    ),
            )
            .when(failure.show_output, |el| {
                let text = failure
                    .output
                    .clone()
                    .unwrap_or_else(|| failure.message.clone());
                el.child(
                    div()
                        .rounded(zpx(3.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.surface)
                        .p(zpx(10.0))
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(text),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(zpx(8.0))
                    .child(tracked(
                        output_id.clone(),
                        button(SharedString::from(output_id), false, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(f) = this.clis.failures.get_mut(idx) {
                                    f.show_output = !f.show_output;
                                    cx.notify();
                                }
                            }))
                            .child(if failure.show_output {
                                "Hide output"
                            } else {
                                "Show output"
                            }),
                    ))
                    .child(tracked(
                        link_id.clone(),
                        button(SharedString::from(link_id), false, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(move |_, _, cx| {
                                crate::effects::open_link(url.clone(), cx);
                            })
                            .child(link.label)
                            .child(icon(Key::External, IconSize::Xs)),
                    )),
            )
    }

    fn render_terminal_section(&self, t: Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let (_, view) = self.clis.terminal.as_ref()?;
        Some(
            div()
                .mt(zpx(8.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(terminal_box(view, 220.0, t))
                .when(self.clis.terminal_exited, |el| {
                    el.child(
                        div().flex().child(tracked(
                            "setup-terminal-close",
                            button("setup-terminal-close", false, true, Ground::Panel, t)
                                .h(zpx(28.0))
                                .py_0()
                                .typed(Type::Ui)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some((_, view)) = this.clis.terminal.take() {
                                        view.update(cx, |v, cx| v.close(cx));
                                    }
                                    cx.notify();
                                }))
                                .child("Close terminal"),
                        )),
                    )
                }),
        )
    }

    fn render_methods_error(&self, t: Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let cli_err = (!self.clis.methods_loading)
            .then(|| {
                self.clis
                    .cli_methods
                    .as_ref()
                    .and_then(|r| r.as_ref().err())
            })
            .flatten();
        let tool_err = (!self.clis.methods_loading)
            .then(|| {
                self.clis
                    .tool_methods
                    .as_ref()
                    .and_then(|r| r.as_ref().err())
            })
            .flatten();
        let err = cli_err.or(tool_err)?;
        Some(
            div()
                .mt(zpx(8.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(error_note(err, None, t))
                .child(
                    div().flex().child(tracked(
                        "setup-methods-retry",
                        button("setup-methods-retry", false, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ensure_methods(cx);
                                cx.notify();
                            }))
                            .child("Try again"),
                    )),
                ),
        )
    }

    fn render_agents_error(
        &self,
        status: &SetupStatus,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let message = status.agents_error.as_ref()?;
        let err = crate::error::UiError {
            code: "agents_error".into(),
            message: message.clone(),
            remedy: None,
        };
        Some(
            div()
                .mt(zpx(8.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(error_note(&err, None, t))
                .child(
                    div().flex().child(tracked(
                        "setup-agents-error-retry",
                        button("setup-agents-error-retry", false, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh_status(window, cx);
                            }))
                            .child("Try again"),
                    )),
                ),
        )
    }

    fn render_unchecked_error(&self, t: Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let err = self.clis.unchecked_error.as_ref()?;
        Some(
            div()
                .mt(zpx(8.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(error_note(err, None, t))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "setup-unchecked-retry",
                            button(
                                "setup-unchecked-retry",
                                false,
                                !self.clis.linking,
                                Ground::Panel,
                                t,
                            )
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(|this, _, _, cx| this.retry_link(cx)))
                            .child("Try again"),
                        ))
                        .child(tracked(
                            "setup-reinstall-anyway",
                            button(
                                "setup-reinstall-anyway",
                                false,
                                !self.clis.linking,
                                Ground::Panel,
                                t,
                            )
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_reinstall_agents_anyway(cx);
                            }))
                            .child("Reinstall anyway"),
                        )),
                ),
        )
    }

    fn render_link_error(&self, t: Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let err = self.clis.link_error.as_ref()?;
        Some(
            div()
                .mt(zpx(8.0))
                .flex()
                .flex_col()
                .gap(zpx(10.0))
                .child(
                    div()
                        .rounded(zpx(3.0))
                        .border_1()
                        .border_color(t.bad.opacity(0.3))
                        .bg(t.bad.opacity(0.08))
                        .p(zpx(12.0))
                        .flex()
                        .items_start()
                        .gap(zpx(10.0))
                        .child(failed_dot(t))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(zpx(4.0))
                                .child(
                                    div()
                                        .typed(Type::Body)
                                        .text_color(t.bad_ink)
                                        .child(err.message.clone()),
                                )
                                .children(err.detail.clone().map(|d| {
                                    div().typed(Type::Body).text_color(t.ink_dim).child(d)
                                })),
                        ),
                )
                .when(err.show_output, |el| {
                    let out = err
                        .output
                        .clone()
                        .or_else(|| err.detail.clone())
                        .unwrap_or_default();
                    el.child(
                        div()
                            .rounded(zpx(3.0))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.surface)
                            .p(zpx(10.0))
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(out),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "setup-link-retry",
                            button(
                                "setup-link-retry",
                                false,
                                !self.clis.linking,
                                Ground::Panel,
                                t,
                            )
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(|this, _, _, cx| this.retry_link(cx)))
                            .child("Try again"),
                        ))
                        .child(tracked(
                            "setup-link-output",
                            button("setup-link-output", false, true, Ground::Panel, t)
                                .h(zpx(28.0))
                                .py_0()
                                .typed(Type::Ui)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(e) = this.clis.link_error.as_mut() {
                                        e.show_output = !e.show_output;
                                        cx.notify();
                                    }
                                }))
                                .child(if err.show_output {
                                    "Hide output"
                                } else {
                                    "Show output"
                                }),
                        )),
                ),
        )
    }

    fn render_edited_box(&self, t: Tokens, cx: &mut Context<Self>) -> Option<Div> {
        if self.clis.edited_paths.is_empty() {
            return None;
        }
        let paths = self.clis.edited_paths.iter().map(|path| {
            div()
                .typed(Type::Meta)
                .text_color(t.ink_2)
                .truncate()
                .child(path.clone())
        });
        Some(
            div()
                .mt(zpx(8.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.warn.opacity(0.35))
                .bg(t.panel)
                .p(zpx(12.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(
                            div()
                                .text_color(t.warn_ink)
                                .child(icon(Key::Warning, IconSize::Sm)),
                        )
                        .child(
                            div()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(if self.clis.edited_changed {
                                    "The list of edited files changed"
                                } else {
                                    "Agent files may have been edited"
                                }),
                        ),
                )
                .child(div().flex().flex_col().gap(zpx(4.0)).children(paths))
                .child(
                    div().flex().justify_end().child(tracked(
                        "setup-replace-edited",
                        button(
                            "setup-replace-edited",
                            true,
                            !self.clis.replacing_edited,
                            Ground::Panel,
                            t,
                        )
                        .h(zpx(30.0))
                        .py_0()
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_replace_edited(cx)))
                        .child("Replace edited files"),
                    )),
                ),
        )
    }

    fn render_conflicts_box(
        &self,
        conflicts: &[AgentConflict],
        status: &SetupStatus,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if conflicts.is_empty() {
            return None;
        }
        let count = conflicts.len();
        let heading = if count == 1 {
            "1 conflict with a file you already have".to_string()
        } else {
            format!("{count} conflicts with files you already have")
        };
        let can_resolve = status.cli.binary.is_at_least(SETUP_CLI);
        let any_replace = conflicts.iter().any(|c| {
            self.clis
                .conflict_choices
                .get(&c.path)
                .copied()
                .unwrap_or_else(|| default_conflict_action(c))
                == ConflictAction::Replace
        });

        let rows = conflicts.iter().enumerate().map(|(i, conflict)| {
            let path = conflict.path.clone();
            let choice = self
                .clis
                .conflict_choices
                .get(&path)
                .copied()
                .unwrap_or_else(|| default_conflict_action(conflict));
            let replace_id = format!("setup-conflict-replace:{i}");
            let keep_id = format!("setup-conflict-keep:{i}");
            let p1 = path.clone();
            let p2 = path.clone();
            let seg = |id: String,
                       label: &'static str,
                       active: bool,
                       action: ConflictAction,
                       p: String| {
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .relative()
                        .h(zpx(24.0))
                        .px(zpx(10.0))
                        .flex()
                        .items_center()
                        .rounded(zpx(2.0))
                        .typed(Type::Ui)
                        .when(active, |el| {
                            el.bg(t.accent_soft)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink)
                        })
                        .when(!active, |el| {
                            el.text_color(t.ink_dim).hover(move |s| s.text_color(t.ink))
                        })
                        .cursor_pointer()
                        .tab_index(0)
                        .focus_visible(move |s| s.bg(t.accent_soft).text_color(t.ink))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_conflict_action(p.clone(), action, cx);
                        }))
                        .child(label),
                )
            };

            div()
                .flex()
                .items_center()
                .gap(zpx(12.0))
                .min_h(zpx(44.0))
                .border_t_1()
                .border_color(t.edge_2)
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(conflict_icon(conflict.kind), IconSize::Sm)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .typed(Type::Meta)
                        .text_color(t.ink_2)
                        .truncate()
                        .child(display_conflict_path(&path)),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(zpx(2.0))
                        .p(zpx(2.0))
                        .rounded(zpx(3.0))
                        .border_1()
                        .border_color(t.edge)
                        .child(seg(
                            replace_id,
                            "Replace",
                            choice == ConflictAction::Replace,
                            ConflictAction::Replace,
                            p1,
                        ))
                        .child(seg(
                            keep_id,
                            "Keep mine",
                            choice == ConflictAction::Keep,
                            ConflictAction::Keep,
                            p2,
                        )),
                )
        });

        let backup_on = any_replace && self.clis.backup_before_replace;
        let resolve_err = self.clis.resolve_error.as_ref().map(|e| {
            div()
                .border_t_1()
                .border_color(t.edge_2)
                .py(zpx(10.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(error_note(e, None, t))
                .when(self.clis.resolve_needs_reinstall, |el| {
                    el.child(
                        div().flex().child(tracked(
                            "setup-conflict-reinstall",
                            button(
                                "setup-conflict-reinstall",
                                false,
                                !self.clis.linking,
                                Ground::Panel,
                                t,
                            )
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .on_click(cx.listener(|this, _, _, cx| this.retry_link(cx)))
                            .child("Try again"),
                        )),
                    )
                })
        });

        Some(
            div()
                .mt(zpx(8.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.warn.opacity(0.35))
                .bg(t.panel)
                .px(zpx(12.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .h(zpx(44.0))
                        .child(
                            div()
                                .text_color(t.warn_ink)
                                .child(icon(Key::Warning, IconSize::Sm)),
                        )
                        .child(
                            div()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(heading),
                        ),
                )
                .children(rows)
                .children(resolve_err)
                .child(if can_resolve {
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .border_t_1()
                        .border_color(t.edge_2)
                        .py(zpx(10.0))
                        .child(tracked(
                            "setup-conflict-backup",
                            div()
                                .id("setup-conflict-backup")
                                .relative()
                                .flex()
                                .items_center()
                                .gap(zpx(10.0))
                                .when(!any_replace, |el| el.opacity(0.5))
                                .when(any_replace, |el| {
                                    el.cursor_pointer()
                                        .tab_index(0)
                                        .focus_visible(move |s| s.bg(t.accent_soft))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default()
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_conflict_backup(cx);
                                        }))
                                })
                                .child(checkbox(backup_on, 16.0, cx))
                                .child(
                                    div()
                                        .typed(Type::Body)
                                        .text_color(t.ink)
                                        .child("Back up before replacing"),
                                ),
                        ))
                        .child(div().flex_1())
                        .child(tracked(
                            "setup-conflict-apply",
                            button(
                                "setup-conflict-apply",
                                true,
                                !self.clis.resolving,
                                Ground::Panel,
                                t,
                            )
                            .h(zpx(30.0))
                            .py_0()
                            .on_click(cx.listener(|this, _, _, cx| this.apply_conflicts(cx)))
                            .child("Apply"),
                        ))
                } else {
                    div()
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(t.edge_2)
                        .py(zpx(10.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Update the Hyprlayer CLI above to settle conflicts")
                }),
        )
    }

    fn render_backup_notice(&self, t: Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let notice = self.clis.backup_notice.as_ref()?;
        let label = if notice.count == 1 {
            format!("Backed up {}", notice.first_name)
        } else {
            format!("Backed up {}", plural(notice.count, "file"))
        };
        let folder = notice.folder.clone();
        let local = self.is_local_server(cx);
        Some(
            div()
                .mt(zpx(8.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.edge)
                .min_h(zpx(46.0))
                .px(zpx(12.0))
                .py(zpx(8.0))
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .child(div().text_color(t.ok).child(icon(Key::Check, IconSize::Sm)))
                .child(
                    div()
                        .typed(Type::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(label),
                )
                .child(div().flex_1())
                .child(if local {
                    tracked(
                        "setup-show-backup",
                        button("setup-show-backup", false, true, Ground::Panel, t)
                            .h(zpx(30.0))
                            .py_0()
                            .bg(t.panel_2)
                            .on_click(move |_, _, cx| {
                                crate::effects::run(
                                    crate::effects::Effect::Reveal {
                                        path: folder.clone(),
                                    },
                                    cx,
                                );
                            })
                            .child(icon(Key::Folder, IconSize::Sm))
                            .child("Show backup"),
                    )
                    .into_any_element()
                } else {
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .truncate()
                        .child(folder.display().to_string())
                        .into_any_element()
                }),
        )
    }

    fn render_manual_card(
        &self,
        rows: &[setup::ManualRow],
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let items = rows.iter().map(|row| {
            let kind = row.kind;
            let method_id = row.method_id;
            let copy_id = format!(
                "setup-copy:{}:{}",
                kind.command_name(),
                method_key(method_id)
            );
            let locate_id = format!("setup-locate:{}", kind.command_name());
            let copied = self.clis.copied == Some((kind, method_id));
            let locating = self.clis.locating == Some(kind);
            let cmd = row.command.clone();
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .px(zpx(10.0))
                .py(zpx(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(zpx(2.0))
                        .child(
                            div()
                                .typed(Type::Ui)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink)
                                .child(row.label.clone()),
                        )
                        .when(!row.command.is_empty(), |el| {
                            el.child(
                                div()
                                    .typed(Type::Meta)
                                    .text_color(t.ink_dim)
                                    .truncate()
                                    .child(row.command.clone()),
                            )
                        }),
                )
                .when(!row.command.is_empty(), |el| {
                    el.child(tracked(
                        copy_id.clone(),
                        button(SharedString::from(copy_id), false, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.copy_command(kind, method_id, cmd.clone(), cx);
                            }))
                            .child(icon(Key::Copy, IconSize::Sm))
                            .child(if copied { "Copied" } else { "Copy" }),
                    ))
                })
                .when(row.locate, |el| {
                    el.child(tracked(
                        locate_id.clone(),
                        button(
                            SharedString::from(locate_id),
                            false,
                            !locating,
                            Ground::Panel,
                            t,
                        )
                        .h(zpx(28.0))
                        .py_0()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.locate_tool(kind, window, cx);
                        }))
                        .child(if locating {
                            spinner(t).into_any_element()
                        } else {
                            icon(Key::Folder, IconSize::Sm).into_any_element()
                        })
                        .child("Locate…"),
                    ))
                })
        });
        card(t)
            .gap(zpx(8.0))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child("Or set it up yourself"),
            )
            .child(div().flex().flex_col().gap(zpx(6.0)).children(items))
            .children(self.clis.locate_error.clone().map(|e| {
                div()
                    .typed(Type::Ui)
                    .text_color(t.bad_ink)
                    .child(format!("Couldn't save the path: {e}"))
            }))
    }
}
