use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, Div, FontWeight, Hsla, Image, IntoElement, ParentElement as _, Styled as _, div,
    rgb, white,
};
use hyprlayer_core::repos::repo_name_from_url;
use hyprlayer_core::runtime::avatars::github_owner;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_models::{ProjectGlyph, ProjectIcon, TileColor};
use hyprlayer_proto::Features;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::picture::picture;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::Tokens;
use hyprlayer_ui::track::tracked_with;

use super::{TILE, TILE_RADIUS};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Badge {
    pub initials: String,
    pub color: TileColor,
}

#[derive(Clone)]
pub(crate) enum TileFace {
    Owner {
        picture: Arc<Image>,
        badge: Option<Badge>,
    },
    Letters {
        initials: String,
        color: TileColor,
    },
    Glyph(ProjectGlyph),
    Image(Arc<Image>),
    Fallback,
}

#[derive(Clone, Copy)]
pub(crate) struct Look {
    pub size: f32,
    pub radius: f32,
    pub picture: f32,
    pub picture_radius: f32,
}

impl Look {
    pub const RAIL: Look = Look {
        size: TILE,
        radius: TILE_RADIUS,
        picture: 30.0,
        picture_radius: 6.0,
    };

    pub const PREVIEW: Look = Look {
        size: 64.0,
        radius: 16.0,
        picture: 48.0,
        picture_radius: 10.0,
    };

    pub fn bare(size: f32) -> Look {
        let radius = (size * TILE_RADIUS / TILE).round();
        Look {
            size,
            radius,
            picture: size,
            picture_radius: radius,
        }
    }

    fn scale(self) -> f32 {
        self.size / TILE
    }
}

static OWNER: ProjectIcon = ProjectIcon::Owner;

pub(crate) fn effective_icon(project: &ProjectView, features: Features) -> &ProjectIcon {
    match features.project_icons {
        true => &project.icon,
        false => &OWNER,
    }
}

pub(crate) fn repo_name(project: &ProjectView) -> String {
    project
        .origin_url
        .as_deref()
        .and_then(repo_name_from_url)
        .unwrap_or_else(|| project.mapped_name.clone())
}

fn camel_words(part: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = part.char_indices().collect();
    let cuts: Vec<usize> = std::iter::once(0)
        .chain(
            chars
                .windows(2)
                .filter(|pair| pair[0].1.is_lowercase() && pair[1].1.is_uppercase())
                .map(|pair| pair[1].0),
        )
        .chain(std::iter::once(part.len()))
        .collect();
    cuts.windows(2).map(|cut| &part[cut[0]..cut[1]]).collect()
}

pub(crate) fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| matches!(c, '-' | '_' | '.') || c.is_whitespace())
        .flat_map(camel_words)
        .filter(|word| !word.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => return "?".into(),
        [word] => word.chars().take(2).collect(),
        [first, second, ..] => first
            .chars()
            .take(1)
            .chain(second.chars().take(1))
            .collect(),
    };
    letters.to_uppercase()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn default_slot(project: &ProjectView) -> usize {
    (fnv1a(repo_name(project).as_bytes()) % TileColor::ALL.len() as u64) as usize
}

pub(crate) fn default_color(project: &ProjectView) -> TileColor {
    TileColor::ALL[default_slot(project)]
}

fn free_color(project: &ProjectView, initials: &str, placed: &[(String, Badge)]) -> TileColor {
    let start = default_slot(project);
    let taken = |color: TileColor| {
        placed
            .iter()
            .any(|(_, badge)| badge.initials == initials && badge.color == color)
    };
    (0..TileColor::ALL.len())
        .map(|step| TileColor::ALL[(start + step) % TileColor::ALL.len()])
        .find(|color| !taken(*color))
        .unwrap_or(TileColor::ALL[start])
}

fn owner_badges(mut group: Vec<&ProjectView>) -> Vec<(String, Badge)> {
    group.sort_by(|a, b| a.path.cmp(&b.path));
    group.into_iter().fold(Vec::new(), |mut placed, project| {
        let initials = initials(&repo_name(project));
        let color = free_color(project, &initials, &placed);
        placed.push((project.path.clone(), Badge { initials, color }));
        placed
    })
}

pub(crate) fn badges(projects: &[ProjectView], features: Features) -> HashMap<String, Badge> {
    projects
        .iter()
        .filter(|p| *effective_icon(p, features) == ProjectIcon::Owner)
        .filter_map(|p| Some((github_owner(p.origin_url.as_deref()?)?, p)))
        .fold(
            HashMap::<String, Vec<&ProjectView>>::new(),
            |mut owners, (owner, p)| {
                owners.entry(owner).or_default().push(p);
                owners
            },
        )
        .into_values()
        .filter(|group| group.len() > 1)
        .flat_map(owner_badges)
        .collect()
}

pub(crate) fn tile_face(
    project: &ProjectView,
    badges: &HashMap<String, Badge>,
    features: Features,
    avatar: Option<Arc<Image>>,
    image: Option<Arc<Image>>,
) -> TileFace {
    match effective_icon(project, features) {
        ProjectIcon::Owner => match avatar {
            Some(picture) => TileFace::Owner {
                picture,
                badge: badges.get(&project.path).cloned(),
            },
            None => TileFace::Fallback,
        },
        ProjectIcon::Letters { color } => TileFace::Letters {
            initials: initials(&repo_name(project)),
            color: *color,
        },
        ProjectIcon::Glyph { glyph } => TileFace::Glyph(*glyph),
        ProjectIcon::Image { .. } => image.map_or(TileFace::Fallback, TileFace::Image),
    }
}

pub(crate) fn tile_fill(color: TileColor) -> Hsla {
    rgb(match color {
        TileColor::Slate => 0x5b6170,
        TileColor::Red => 0xc23b3b,
        TileColor::Orange => 0xb8561b,
        TileColor::Amber => 0x946400,
        TileColor::Green => 0x2f7d4a,
        TileColor::Teal => 0x17808a,
        TileColor::Blue => 0x2f6fd0,
        TileColor::Violet => 0x7350c8,
    })
    .into()
}

pub(crate) fn glyph_key(glyph: ProjectGlyph) -> Key {
    match glyph {
        ProjectGlyph::Code => Key::Code,
        ProjectGlyph::Terminal => Key::Terminal,
        ProjectGlyph::Globe => Key::Globe,
        ProjectGlyph::Library => Key::Library,
        ProjectGlyph::Server => Key::Server,
        ProjectGlyph::Device => Key::Device,
        ProjectGlyph::Layers => Key::Layers,
        ProjectGlyph::Star => Key::Star,
        ProjectGlyph::Goal => Key::Goal,
        ProjectGlyph::Ship => Key::Ship,
        ProjectGlyph::Skill => Key::Skill,
        ProjectGlyph::Workshop => Key::Workshop,
        ProjectGlyph::Research => Key::Research,
        ProjectGlyph::Plugin => Key::Plugin,
        ProjectGlyph::Hash => Key::Hash,
        ProjectGlyph::Braces => Key::Braces,
    }
}

fn glyph_size(size: f32) -> Size {
    match size {
        s if s >= 56.0 => Size::Lg,
        s if s >= 32.0 => Size::Rail,
        _ => Size::Xs,
    }
}

pub(crate) fn letter_tile(name: &str, size: f32, radius: f32, t: Tokens) -> Div {
    let letter = name
        .chars()
        .next()
        .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
    div()
        .relative()
        .flex_none()
        .size(zpx(size))
        .rounded(zpx(radius))
        .flex()
        .items_center()
        .justify_center()
        .bg(t.edge)
        .text_size(zpx((size * 0.5).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_dim)
        .child(letter)
}

fn square(size: f32) -> Div {
    div()
        .relative()
        .flex_none()
        .size(zpx(size))
        .flex()
        .items_center()
        .justify_center()
}

pub(crate) fn face_body(
    face: &TileFace,
    name: &str,
    look: Look,
    kind: &str,
    key: &str,
    t: Tokens,
) -> AnyElement {
    let fallback = |size: f32, radius: f32| {
        let name = name.to_string();
        move || letter_tile(&name, size, radius, t).into_any_element()
    };
    match face {
        TileFace::Owner {
            picture: source, ..
        } => square(look.size)
            .child(tracked_with(
                || format!("{kind}-avatar:{key}"),
                square(look.picture).child(picture(
                    source.clone(),
                    look.picture,
                    look.picture_radius,
                    fallback(look.picture, look.picture_radius),
                )),
            ))
            .into_any_element(),
        TileFace::Letters { initials, color } => tracked_with(
            || format!("{kind}-icon-letters:{key}:{initials}:{}", color.as_str()),
            square(look.size)
                .rounded(zpx(look.radius))
                .bg(tile_fill(*color))
                .text_size(zpx((15.0 * look.scale()).round()))
                .font_weight(FontWeight::BOLD)
                .text_color(white())
                .child(initials.clone()),
        )
        .into_any_element(),
        TileFace::Glyph(glyph) => tracked_with(
            || format!("{kind}-icon-glyph:{key}:{}", glyph.as_str()),
            square(look.size)
                .rounded(zpx(look.radius))
                .bg(t.surface_2)
                .text_color(t.ink)
                .child(icon(glyph_key(*glyph), glyph_size(look.size))),
        )
        .into_any_element(),
        TileFace::Image(source) => tracked_with(
            || format!("{kind}-icon-image:{key}"),
            square(look.size).child(picture(
                source.clone(),
                look.size,
                look.radius,
                fallback(look.size, look.radius),
            )),
        )
        .into_any_element(),
        TileFace::Fallback => tracked_with(
            || format!("{kind}-avatar-letter:{key}"),
            letter_tile(name, look.size, look.radius, t),
        )
        .into_any_element(),
    }
}

pub(crate) fn face_badge(
    face: &TileFace,
    look: Look,
    kind: &str,
    key: &str,
    t: Tokens,
) -> Option<Div> {
    let TileFace::Owner {
        badge: Some(badge), ..
    } = face
    else {
        return None;
    };
    let px = |v: f32| zpx(v * look.scale());
    Some(tracked_with(
        || {
            format!(
                "{kind}-avatar-badge:{key}:{}:{}",
                badge.initials,
                badge.color.as_str()
            )
        },
        div()
            .absolute()
            .left(px(-4.0))
            .bottom(px(-4.0))
            .h(px(17.0))
            .min_w(px(20.0))
            .px(px(3.0))
            .rounded(px(5.0))
            .border(px(2.0))
            .border_color(t.surface)
            .bg(tile_fill(badge.color))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(9.5))
            .line_height(px(13.0))
            .font_weight(FontWeight::BOLD)
            .text_color(white())
            .child(badge.initials.clone()),
    ))
}

pub(crate) fn face_tile(
    face: &TileFace,
    name: &str,
    look: Look,
    kind: &str,
    key: &str,
    t: Tokens,
) -> AnyElement {
    square(look.size)
        .child(face_body(face, name, look, kind, key, t))
        .children(face_badge(face, look, kind, key, t))
        .into_any_element()
}
