//! `PromptChips.tsx`: the pinned prompts above the composer; a click fills in the prompt's
//! `/command`, or runs the prompt when that command isn't its own.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, App, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity,
    Window,
};
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::features::session::complete;
use crate::features::session::composer::Composer;
use crate::keymap::format_chord;

/// The composer's own `set_text`: the draft and where its caret lands.
pub type Fill = fn(&mut Composer, &str, usize, &mut Window, &mut Context<'_, Composer>);

/// `usePinnedPrompts`: pinned, with a body for this project.
fn pinned<'a>(prompts: &'a [CustomPrompt], project: &str) -> Vec<&'a CustomPrompt> {
    prompts
        .iter()
        .filter(|p| p.pinned && !complete::effective_body(p, project).trim().is_empty())
        .collect()
}

pub(super) fn pinned_names(prompts: &[CustomPrompt], project: &str) -> Vec<String> {
    pinned(prompts, project)
        .into_iter()
        .map(|p| p.name.clone())
        .collect()
}

/// `prefillSlashCommand`: the draft's own leading `/command` gives way to this one.
fn prefill(draft: &str, slug: &str) -> String {
    let rest = draft.trim_start();
    let rest = rest
        .strip_prefix('/')
        .map(|r| {
            r.trim_start_matches(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                .trim_start()
        })
        .unwrap_or(draft);
    match rest {
        "" => format!("/{slug} "),
        rest => format!("/{slug} {rest}"),
    }
}

/// `PromptChips`, above the composer box.
pub fn chips(
    prompts: &[CustomPrompt],
    offered: &[(String, &CustomPrompt)],
    project: &str,
    draft: &str,
    fill: Fill,
    cx: &mut Context<Composer>,
) -> Option<impl IntoElement> {
    render_chips(prompts, offered, project, draft, cx.weak_entity(), fill, cx)
}

fn render_chips(
    prompts: &[CustomPrompt],
    offered: &[(String, &CustomPrompt)],
    project: &str,
    draft: &str,
    composer: WeakEntity<Composer>,
    fill: Fill,
    cx: &App,
) -> Option<impl IntoElement> {
    let shown = pinned(prompts, project);
    if shown.is_empty() {
        return None;
    }
    let t = tokens(cx);
    let mac = cfg!(target_os = "macos");
    let chips = shown.into_iter().enumerate().map(|(i, p)| {
        let slug = complete::prompt_slug(&p.name);
        let own = offered
            .iter()
            .any(|(s, q)| *s == slug && std::ptr::eq(*q, p));
        let run = (!own).then(|| p.clone());
        let text = prefill(draft, &slug);
        let caret = slug.len() + 2;
        let composer = composer.clone();
        let id = format!("prompt-chip:{i}");
        let name = if p.name.is_empty() {
            "Prompt"
        } else {
            p.name.as_str()
        };
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .rounded(zpx(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .px(zpx(8.))
                .py(zpx(4.))
                .typed(Type::Ui)
                .text_color(t.ink)
                .cursor_pointer()
                .hover(move |s| {
                    s.border_color(t.accent.opacity(0.5))
                        .bg(t.accent.opacity(0.1))
                })
                .on_click(move |_, window, cx| {
                    let _ = composer.update(cx, |c, cx| match &run {
                        Some(prompt) => c.run_pinned(prompt.clone(), window, cx),
                        None => {
                            fill(c, &text, caret, window, cx);
                            c.focus(window, cx);
                        }
                    });
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(t.accent)
                        .child(icon(Key::Prompt, Size::Xs)),
                )
                .child(div().max_w(zpx(176.)).truncate().child(name.to_string()))
                .when_some(p.chord.as_deref(), |el, chord| {
                    el.child(
                        div()
                            .rounded(zpx(4.))
                            .bg(t.edge.opacity(0.6))
                            .px(zpx(4.))
                            .py(zpx(2.))
                            .typed(Type::UiSm)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink_dim)
                            .child(format_chord(chord, mac)),
                    )
                }),
        )
    });
    Some(
        div().w_full().flex().justify_end().child(
            div()
                .mb(zpx(6.))
                .max_w(relative(0.7))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(zpx(6.))
                .children(chips),
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{AppContext as _, TestAppContext};
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_ui::theme;

    use super::*;
    use crate::connection::Connection;
    use crate::features::session_extras::Extras;
    use crate::io::Io;

    fn sample_prompt(name: &str, pinned: bool) -> CustomPrompt {
        CustomPrompt {
            id: name.to_lowercase(),
            name: name.to_string(),
            body: "Review this diff".to_string(),
            chord: None,
            overrides: Default::default(),
            pinned,
        }
    }

    fn noop_fill(
        _: &mut Composer,
        _: &str,
        _: usize,
        _: &mut Window,
        _: &mut Context<'_, Composer>,
    ) {
    }

    #[gpui::test]
    fn chips_render_does_not_update_extras_global(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("hl-prompts-test-{}", std::process::id()));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        let updates = Rc::new(Cell::new(0usize));
        let updates_obs = updates.clone();

        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            crate::features::session_extras::register(
                connection,
                io.clone(),
                WeakEntity::new_invalid(),
                cx,
            );
            cx.new(|cx| {
                cx.observe_global::<Extras>(move |_, _| updates_obs.set(updates_obs.get() + 1))
                    .detach();
            });

            let prompts = vec![
                sample_prompt("Review diff", true),
                sample_prompt("Unpinned", false),
            ];
            let offered: Vec<(String, &CustomPrompt)> = Vec::new();
            for _ in 0..5 {
                assert!(render_chips(
                    &prompts,
                    &offered,
                    "/proj",
                    "",
                    WeakEntity::new_invalid(),
                    noop_fill,
                    cx,
                )
                .is_some());
            }
            assert_eq!(pinned_names(&prompts, "/proj"), vec!["Review diff"]);
        });

        assert_eq!(
            updates.get(),
            0,
            "rendering prompt chips must not mutate the Extras global"
        );
    }
}
