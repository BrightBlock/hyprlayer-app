//! The twelve v4 type tokens (ADR-0006 "v4 type scale"). Callers name a token, never a size.
//! Tracking lives in each tracked token's face (`fonts`). GPUI has no text transform, so
//! `label`/`tag` callers uppercase their text.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{
    App, DefiniteLength, Div, FontFeatures, FontWeight, ParentElement, Pixels, Rems, Styled,
    Window, div,
};

use crate::scale::zpx;

use crate::fonts;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Display,
    H1,
    H2,
    H3,
    Title,
    BodyLg,
    Body,
    Ui,
    UiSm,
    Meta,
    Label,
    Tag,
}

#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub size: f32,
    pub line_height: f32,
    pub weight: FontWeight,
    pub family: &'static str,
}

impl Type {
    pub const ALL: [Type; 12] = [
        Self::Display,
        Self::H1,
        Self::H2,
        Self::H3,
        Self::Title,
        Self::BodyLg,
        Self::Body,
        Self::Ui,
        Self::UiSm,
        Self::Meta,
        Self::Label,
        Self::Tag,
    ];

    /// In the picked Interface and Code fonts (`fonts::pick`).
    pub fn spec(self) -> Spec {
        let (sans, mono) = (fonts::sans(), fonts::mono());
        let (size, line_height, weight, family) = match self {
            Self::Display => (46.0, 60.0 / 46.0, FontWeight::NORMAL, fonts::DISPLAY_M20),
            Self::H1 => (28.0, 36.0 / 28.0, FontWeight::NORMAL, fonts::DISPLAY_M20),
            Self::H2 => (22.0, 1.2, FontWeight::BOLD, sans.m10),
            Self::H3 => (19.0, 1.25, FontWeight::BOLD, sans.m10),
            Self::Title => (15.0, 1.3, FontWeight::BOLD, sans.m10),
            Self::BodyLg => (14.5, 1.65, FontWeight::NORMAL, sans.family),
            Self::Body => (13.0, 1.4, FontWeight::NORMAL, sans.family),
            Self::Ui => (12.5, 1.35, FontWeight::NORMAL, sans.family),
            Self::UiSm => (11.5, 1.35, FontWeight::NORMAL, sans.family),
            Self::Meta => (11.0, 1.4, FontWeight::NORMAL, mono.family),
            Self::Label => (10.0, 1.2, FontWeight::SEMIBOLD, mono.p70),
            Self::Tag => (9.5, 1.0, FontWeight::SEMIBOLD, mono.p20),
        };
        Spec {
            size,
            line_height,
            weight,
            family,
        }
    }

    pub fn size(self) -> Rems {
        zpx(self.spec().size * text_scale())
    }

    pub fn line_height(self) -> DefiniteLength {
        self.leading(self.spec().line_height)
    }

    pub fn leading(self, ratio: f32) -> DefiniteLength {
        line_height(self.spec().size * text_scale() * ratio)
    }

    /// CSS's `ch`: the advance of "0" in this token's face, at the window's zoom.
    pub fn ch(self, window: &Window, cx: &App) -> Pixels {
        let spec = self.spec();
        let text = cx.text_system();
        let font = gpui::Font {
            weight: spec.weight,
            ..gpui::font(spec.family)
        };
        text.ch_advance(
            text.resolve_font(&font),
            self.size().to_pixels(window.rem_size()),
        )
        .unwrap_or_default()
    }
}

pub const PROSE: f32 = 1.65;

static TEXT_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// The Text size setting: text only, spacing keeps its size. Process-wide, as `typed` has no `App`.
pub fn set_text_scale(scale: f32) {
    TEXT_SCALE.store(scale.to_bits(), Ordering::Relaxed);
}

fn text_scale() -> f32 {
    f32::from_bits(TEXT_SCALE.load(Ordering::Relaxed))
}

/// WebKit truncates a line box to whole pixels; GPUI rounds, so 16.875 would lay out at 17, not 16.
/// WebView2 keeps the fraction, which rounding matches best.
fn line_height(css: f32) -> DefiniteLength {
    if cfg!(windows) {
        zpx(css.round()).into()
    } else {
        zpx(css.floor()).into()
    }
}

pub trait Typed: Styled + Sized {
    fn typed(self, token: Type) -> Self {
        let spec = token.spec();
        self.text_size(token.size())
            .line_height(token.line_height())
            .font_weight(spec.weight)
            .font_family(spec.family)
    }

    /// `leading-none` on `token`'s size.
    fn leading_none(self, token: Type) -> Self {
        self.line_height(line_height(token.spec().size * text_scale()))
    }

    /// `tabular-nums`.
    fn tabular(self) -> Self {
        static TNUM: std::sync::LazyLock<FontFeatures> =
            std::sync::LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
        self.font_features(TNUM.clone())
    }
}

impl<T: Styled + Sized> Typed for T {}

pub fn title(token: Type, text: String, cx: &App) -> Div {
    let covers = |family: &'static str| {
        let fonts = cx.text_system();
        let font = fonts.resolve_font(&gpui::font(family));
        text.chars()
            .all(|c| fonts.advance(font, gpui::px(1.0), c).is_ok())
    };
    let face = |sans: fonts::Sans| match token {
        Type::H3 => sans.m10,
        _ => sans.m20,
    };
    let picked = face(fonts::sans());
    let (family, weight) = match covers(fonts::DISPLAY_M20) {
        true => (fonts::DISPLAY_M20, FontWeight::NORMAL),
        false => (
            [picked, face(fonts::SANS_FAMILIES[0])]
                .into_iter()
                .find(|family| covers(family))
                .unwrap_or(picked),
            FontWeight::BOLD,
        ),
    };
    div()
        .typed(token)
        .font_family(family)
        .font_weight(weight)
        .child(text)
}

/// `ChordHint`: medium weight on the meta token, with macOS's `0.14em` tracking after each glyph.
pub fn chord_hint(chord: &str) -> Div {
    let track = if cfg!(target_os = "macos") { 0.14 } else { 0.0 };
    div()
        .flex()
        .typed(Type::Meta)
        .font_weight(FontWeight::MEDIUM)
        .children(
            chord
                .chars()
                .map(|c| div().mr(Type::Meta.size() * track).child(c.to_string())),
        )
}
