use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, Div, ElementId, Entity, InteractiveElement as _, ParentElement as _,
    PathPromptOptions, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    white,
};
use hyprlayer_client::error::AppError;
use hyprlayer_core::CoreError;
use hyprlayer_core::runtime::projects::{MAX_PROJECT_ICON_SOURCE_BYTES, ProjectView};
use hyprlayer_models::{ProjectGlyph, ProjectIcon, TileColor};
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::{icon_button, icon_label_button};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{pick, segmented_with};
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use super::ProjectSettings;
use super::view::{card_copy, section, section_heading};
use crate::error::UiError;
use crate::features::projects::Sidebar;
use crate::features::projects::face::{self, Look};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Owner,
    Letters,
    Glyph,
    Image,
}

impl Choice {
    const ALL: [Choice; 4] = [Choice::Owner, Choice::Letters, Choice::Glyph, Choice::Image];

    fn of(icon: &ProjectIcon) -> Choice {
        match icon {
            ProjectIcon::Owner => Choice::Owner,
            ProjectIcon::Letters { .. } => Choice::Letters,
            ProjectIcon::Glyph { .. } => Choice::Glyph,
            ProjectIcon::Image { .. } => Choice::Image,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Choice::Owner => "owner",
            Choice::Letters => "letters",
            Choice::Glyph => "glyph",
            Choice::Image => "image",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Choice::Owner => "Organization avatar",
            Choice::Letters => "Letters",
            Choice::Glyph => "Icon",
            Choice::Image => "Image",
        }
    }

    fn parse(id: &str) -> Option<Choice> {
        Choice::ALL.into_iter().find(|c| c.id() == id)
    }
}

pub(super) enum IconSave {
    Idle,
    Setting,
    Uploading,
    Failed(UiError),
}

impl IconSave {
    fn settled<T>(result: Result<T, UiError>) -> Self {
        result.err().map_or(Self::Idle, Self::Failed)
    }

    fn pending(&self) -> bool {
        matches!(self, Self::Setting | Self::Uploading)
    }

    fn uploading(&self) -> bool {
        matches!(self, Self::Uploading)
    }

    fn error(&self) -> Option<&UiError> {
        match self {
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }
}

pub(super) struct IconCard {
    pub sidebar: Entity<Sidebar>,
    pub picked: Option<(Choice, ProjectIcon)>,
    pub save: IconSave,
}

impl IconCard {
    pub fn new(sidebar: Entity<Sidebar>) -> Self {
        Self {
            sidebar,
            picked: None,
            save: IconSave::Idle,
        }
    }
}

fn refusal(error: CoreError) -> WireError {
    AppError::from(error).into()
}

fn icons_unavailable() -> WireError {
    AppError::server_unavailable_with(
        "This Hyprlayer server can't change project icons.",
        "Update it from the Hyprlayer server panel.",
    )
    .into()
}

fn takes_extension(file: &Path) -> bool {
    file.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["png", "jpg", "jpeg"].contains(&e.to_ascii_lowercase().as_str()))
}

async fn read_source(file: PathBuf) -> Result<String, WireError> {
    let unreadable = |e: std::io::Error| WireError::internal(e.to_string());
    let meta = tokio::fs::metadata(&file).await.map_err(unreadable)?;
    if !meta.is_file() {
        return Err(refusal(CoreError::ProjectIconUnsupported));
    }
    let cap = MAX_PROJECT_ICON_SOURCE_BYTES as u64;
    if meta.len() > cap {
        return Err(refusal(CoreError::ProjectIconTooLarge));
    }
    let mut bytes = Vec::new();
    tokio::fs::File::open(&file)
        .await
        .map_err(unreadable)?
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(unreadable)?;
    match bytes.len() as u64 > cap {
        true => Err(refusal(CoreError::ProjectIconTooLarge)),
        false => Ok(B64.encode(bytes)),
    }
}

impl ProjectSettings {
    pub(super) fn icons_available(&self, cx: &App) -> bool {
        self.icon.sidebar.read(cx).features().project_icons
    }

    fn icon_project<'a>(&self, cx: &'a App) -> Option<&'a ProjectView> {
        self.icon.sidebar.read(cx).project(&self.path, cx)
    }

    fn current_icon(&self, cx: &App) -> ProjectIcon {
        self.icon_project(cx)
            .map(|p| p.icon.clone())
            .unwrap_or_default()
    }

    fn shown_choice(&self, cx: &App) -> Choice {
        let current = self.current_icon(cx);
        self.icon
            .picked
            .as_ref()
            .filter(|(_, over)| *over == current)
            .map_or_else(|| Choice::of(&current), |(choice, _)| *choice)
    }

    fn pick_choice(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current_icon(cx);
        self.icon.picked = Some((choice, current.clone()));
        self.icon.save = IconSave::Idle;
        let default_color = self
            .icon_project(cx)
            .map_or(TileColor::Slate, face::default_color);
        let next = match (choice, &current) {
            (_, current) if Choice::of(current) == choice => None,
            (Choice::Owner, _) => Some(ProjectIcon::Owner),
            (Choice::Letters, _) => Some(ProjectIcon::Letters {
                color: default_color,
            }),
            (Choice::Glyph, _) => Some(ProjectIcon::Glyph {
                glyph: ProjectGlyph::Code,
            }),
            (Choice::Image, _) => None,
        };
        match next {
            Some(icon) => self.set_icon(icon, window, cx),
            None => cx.notify(),
        }
    }

    fn set_icon(&mut self, icon: ProjectIcon, window: &mut Window, cx: &mut Context<Self>) {
        self.icon.picked = Some((Choice::of(&icon), self.current_icon(cx)));
        self.icon.save = IconSave::Setting;
        self.call(
            move |c, path| async move {
                if !c.server_features().project_icons {
                    return Err(icons_unavailable());
                }
                // server-compat: gated on project_icons
                c.set_project_icon(path, icon).await
            },
            |this, result, _, cx| {
                if result.is_err() {
                    this.icon.picked = None;
                }
                this.icon.save = IconSave::settled(result);
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn choose_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = crate::features::prompts::injected_pick(cx) {
            return self.upload_image(file, window, cx);
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(file) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| this.upload_image(file, window, cx));
        })
        .detach();
    }

    fn upload_image(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !takes_extension(&file) {
            self.icon.save =
                IconSave::Failed(UiError::from(refusal(CoreError::ProjectIconUnsupported)));
            cx.notify();
            return;
        }
        let expected = self.current_icon(cx);
        self.icon.save = IconSave::Uploading;
        self.call(
            move |c, path| async move {
                if !c.server_features().project_icons {
                    return Err(icons_unavailable());
                }
                let data = read_source(file).await?;
                // server-compat: gated on project_icons
                c.upload_project_icon(path, data, expected).await
            },
            |this, result, _, cx| {
                let stale = CoreError::ProjectIconStale.code();
                if result.as_ref().is_err_and(|error| error.code == stale) {
                    this.icon.picked = None;
                }
                this.icon.save = IconSave::settled(result);
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn icon_dump(&self, cx: &App) -> Value {
        json!({
            "available": self.icons_available(cx),
            "current": self.current_icon(cx),
            "choice": self.shown_choice(cx).id(),
            "saving": self.icon.save.pending(),
            "uploading": self.icon.save.uploading(),
            "error": self.icon.save.error().map(|e| &e.message),
            "errorCode": self.icon.save.error().map(|e| &e.code),
        })
    }

    fn render_swatches(&self, current: &ProjectIcon, locked: bool, cx: &App) -> Div {
        let t = tokens(cx);
        let chosen = match current {
            ProjectIcon::Letters { color } => Some(*color),
            _ => None,
        };
        div()
            .flex()
            .flex_wrap()
            .gap(zpx(8.0))
            .children(TileColor::ALL.into_iter().map(|color| {
                let key: SharedString = format!("icon-color:{}", color.as_str()).into();
                let on = chosen == Some(color);
                let pick = self.on(move |this, window, cx| {
                    this.set_icon(ProjectIcon::Letters { color }, window, cx)
                });
                tracked(
                    key.clone(),
                    div()
                        .id(ElementId::Name(key))
                        .size(zpx(28.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(if on {
                            t.accent
                        } else {
                            gpui::transparent_black()
                        })
                        .bg(face::tile_fill(color))
                        .text_color(white())
                        .when(on, |el| el.child(icon(Key::Check, Size::Xs)))
                        .map(|el| match locked {
                            true => el.opacity(0.5),
                            false => el
                                .cursor_pointer()
                                .on_click(move |_, window, cx| pick(window, cx)),
                        }),
                )
            }))
    }

    fn render_glyphs(&self, current: &ProjectIcon, locked: bool, cx: &App) -> Div {
        let t = tokens(cx);
        let chosen = match current {
            ProjectIcon::Glyph { glyph } => Some(*glyph),
            _ => None,
        };
        div()
            .flex()
            .flex_wrap()
            .max_w(zpx(320.0))
            .gap(zpx(6.0))
            .children(ProjectGlyph::ALL.into_iter().map(|glyph| {
                let key: SharedString = format!("icon-glyph:{}", glyph.as_str()).into();
                let on = chosen == Some(glyph);
                let pick = self.on(move |this, window, cx| {
                    this.set_icon(ProjectIcon::Glyph { glyph }, window, cx)
                });
                tracked(
                    key.clone(),
                    icon_button(ElementId::Name(key), on, locked, cx)
                        .border_1()
                        .border_color(if on { t.accent } else { t.edge })
                        .child(icon(face::glyph_key(glyph), Size::Md))
                        .when(!locked, |el| {
                            el.on_click(move |_, window, cx| pick(window, cx))
                        }),
                )
            }))
    }

    fn render_image_choice(&self, cx: &App) -> Div {
        let label = match self.icon.save.uploading() {
            true => "Uploading…",
            false => "Choose image…",
        };
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(zpx(8.0))
            .child(icon_label_button(
                "icon-image-choose",
                Some(Key::Image),
                label,
                self.icon.save.pending(),
                self.on(|this, window, cx| this.choose_image(window, cx)),
                cx,
            ))
            .child(card_copy(
                "A PNG or JPEG of 4 MB or less, cropped to its centre square.",
                cx,
            ))
    }

    pub(super) fn render_icon(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let current = self.current_icon(cx);
        let choice = self.shown_choice(cx);
        let locked = self.icon.save.uploading();
        let preview = self.icon.sidebar.read(cx).project_tile(
            &self.path,
            Look::PREVIEW,
            "icon-preview",
            t,
            cx,
        );
        let choices: Vec<(&str, &str, bool)> = Choice::ALL
            .iter()
            .map(|c| (c.id(), c.label(), locked))
            .collect();
        let this = self.this.clone();
        let picker = segmented_with(
            "icon-choice",
            &choices,
            choice.id(),
            pick(move |id, window, cx| {
                let Some(choice) = Choice::parse(id) else {
                    return;
                };
                let _ = this.update(cx, |this, cx| this.pick_choice(choice, window, cx));
            }),
            Ground::Panel,
            cx,
        );
        let detail = match choice {
            Choice::Owner => card_copy(
                "The GitHub owner's avatar. When another project shares the owner, a badge with this repo's initials sets them apart.",
                cx,
            ),
            Choice::Letters => self.render_swatches(&current, locked, cx),
            Choice::Glyph => self.render_glyphs(&current, locked, cx),
            Choice::Image => self.render_image_choice(cx),
        };
        let dismiss = self.on(|this, _, cx| {
            this.icon.save = IconSave::Idle;
            cx.notify();
        });
        section("psettings-icon")
            .child(section_heading("Icon", cx))
            .child(card_copy(
                "How this project shows on the rail and in the title bar. Saved with the project on its server, so every computer that connects shows the same icon.",
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(zpx(16.0))
                    .children(preview)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap(zpx(12.0))
                            .child(picker)
                            .child(detail),
                    ),
            )
            .children(
                self.icon
                    .save
                    .error()
                    .map(|e| div().mt(zpx(12.0)).child(self.note("icon-error", e, Some(dismiss), cx))),
            )
    }
}
