//! The v4 palettes from `src/index.css` (`html.dark`, `html.light`) as semantic tokens.
//! Light values the CSS derives with `color-mix()` are resolved here (ADR-0006's v4 table).

use gpui::{App, Global, Hsla, WindowAppearance, rgb, rgba};
use gpui_component::{Theme, ThemeMode};

use crate::code;
pub use crate::ground::Ground;
use crate::ground::{self, Shade};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Dark,
    Light,
}

impl Mode {
    pub fn from_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::Light,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    pub surface: Hsla,
    pub surface_2: Hsla,
    pub panel: Hsla,
    pub panel_2: Hsla,
    pub edge: Hsla,
    pub edge_2: Hsla,
    pub line_strong: Hsla,
    pub ink: Hsla,
    pub ink_2: Hsla,
    pub ink_dim: Hsla,
    pub ink_4: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_ink: Hsla,
    pub accent_soft: Hsla,
    pub link: Hsla,
    pub focus: Hsla,
    pub info: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub warn_ink: Hsla,
    pub bad: Hsla,
    pub bad_ink: Hsla,
    pub danger_ink: Hsla,
    pub diff_add: Hsla,
    pub diff_del: Hsla,
    pub brand: Hsla,
    pub brand_soft: Hsla,
    pub attention: Hsla,
    /// `--color-handoff`: a handoff doc's tone.
    pub handoff: Hsla,
    pub ship: Hsla,
    pub commit: Hsla,
    pub stages: Stages,
    pub folder_stages: Stages,
    pub nebula: Nebula,
    pub tints: Tints,
    pub critters: Critters,
    pub cursor: Cursor,
}

#[derive(Clone, Copy, Debug)]
pub struct Cursor {
    pub bar: Hsla,
    pub rest: Hsla,
    pub wash: Hsla,
}

impl Cursor {
    fn of(accent: Hsla, ink: Hsla, ink_4: Hsla) -> Self {
        Self {
            bar: accent,
            rest: ink_4.opacity(0.5),
            wash: ink.opacity(0.045),
        }
    }
}

/// `--color-nebula-*`: the knowledge graph's backdrop and its five hues.
#[derive(Clone, Copy, Debug)]
pub struct Nebula {
    pub bg_0: Hsla,
    pub bg_1: Hsla,
    pub hues: [Hsla; 5],
}

impl Nebula {
    /// `bg-0`, `bg-1`, then `nebula-1` to `nebula-5`.
    pub fn of(v: [[u8; 3]; 7]) -> Self {
        Self {
            bg_0: rgb3(v[0]),
            bg_1: rgb3(v[1]),
            hues: [rgb3(v[2]), rgb3(v[3]), rgb3(v[4]), rgb3(v[5]), rgb3(v[6])],
        }
    }
}

const NEBULA_DARK: [u32; 7] = [
    0x151a26, 0x0c0d11, 0x7dd3fc, 0x93c5fd, 0x60a5fa, 0x818cf8, 0xa78bfa,
];
const NEBULA_LIGHT: [u32; 7] = [
    0xedf0f7, 0xe8e6df, 0x0284c7, 0x2563eb, 0x4f46e5, 0x7c3aed, 0x9333ea,
];

const fn hex7(v: [u32; 7]) -> [[u8; 3]; 7] {
    [
        hex3(v[0]),
        hex3(v[1]),
        hex3(v[2]),
        hex3(v[3]),
        hex3(v[4]),
        hex3(v[5]),
        hex3(v[6]),
    ]
}

#[derive(Clone, Copy, Debug)]
pub struct Critters {
    hues: [Hsla; 8],
    len: usize,
}

const CRITTERS_DARK: [u32; 8] = [
    0x3fd3b6, 0x5ad1ff, 0x8b8cff, 0xb38cff, 0xe879d9, 0xff7ac6, 0xff8f7a, 0x9aa4b2,
];
const CRITTERS_LIGHT: [u32; 8] = [
    0x1f8f7b, 0x2f8fb5, 0x5556c9, 0x7a56c9, 0xa94a9c, 0xc24f93, 0xc9604c, 0x6b7686,
];

impl Critters {
    pub const SLOTS: usize = 8;
    pub const SELECTED: f32 = 0.16;
    const CONTRAST: f32 = 3.0;

    fn set(hues: [u32; 8]) -> Self {
        Self {
            hues: hues.map(c),
            len: hues.len(),
        }
    }

    fn of(hues: impl IntoIterator<Item = Hsla>, panel: Hsla, ink: Hsla) -> Self {
        let distinct = hues
            .into_iter()
            .map(|hue| Self::legible(hue, panel, ink))
            .fold(Vec::<Hsla>::new(), |mut kept, hue| {
                if !kept.iter().any(|k| near(*k, hue)) {
                    kept.push(hue);
                }
                kept
            });
        let len = distinct.len().clamp(1, 8);
        Self {
            hues: std::array::from_fn(|i| distinct.get(i % len).copied().unwrap_or(ink)),
            len,
        }
    }

    fn legible(hue: Hsla, panel: Hsla, ink: Hsla) -> Hsla {
        let end = if panel.l > ink.l { 0.0 } else { 1.0 };
        toward(hue, end, |c| {
            let selected = panel.blend(c.opacity(Self::SELECTED));
            [panel, selected]
                .iter()
                .all(|ground| contrast(c, *ground) >= Self::CONTRAST)
        })
        .unwrap_or(ink)
    }

    pub fn eyes(hue: Hsla, dark: Hsla, light: Hsla) -> Hsla {
        toward(dark, 0.0, |c| contrast(c, hue) >= Self::CONTRAST).unwrap_or(light)
    }

    pub fn pick(&self, seed: usize) -> Hsla {
        self.hues[seed % self.len]
    }
}

fn toward(from: Hsla, end: f32, legible: impl Fn(Hsla) -> bool) -> Option<Hsla> {
    (0..=100)
        .map(|n| Hsla {
            l: from.l + (end - from.l) * n as f32 / 100.0,
            ..from
        })
        .find(|c| legible(*c))
}

fn near(a: Hsla, b: Hsla) -> bool {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    (a.r - b.r).powi(2) + (a.g - b.g).powi(2) + (a.b - b.b).powi(2) < 0.015
}

fn luminance(c: Hsla) -> f32 {
    let c = c.to_rgb();
    let linear = |v: f32| match v <= 0.04045 {
        true => v / 12.92,
        false => ((v + 0.055) / 1.055).powf(2.4),
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

fn contrast(a: Hsla, b: Hsla) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn has_colour(c: Hsla) -> bool {
    const LEAST_SPREAD: f32 = 0.15;
    let c = c.to_rgb();
    c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b) >= LEAST_SPREAD
}

fn legible(hue: Hsla, ground: Hsla, ink: Hsla) -> Hsla {
    let end = if ground.l > ink.l { 0.0 } else { 1.0 };
    toward(hue, end, |c| contrast(c, ground) >= Critters::CONTRAST).unwrap_or(ink)
}

const READABLE: f32 = 4.5;

fn readable(ink: [u8; 3], p: &Palette) -> Hsla {
    let (ink, panel) = (rgb3(ink), rgb3(p.panel));
    let end = if panel.l > ink.l { 0.0 } else { 1.0 };
    toward(ink, end, |c| contrast(c, panel) >= READABLE).unwrap_or(ink)
}

/// The status tints and diff inks `index.css` derives with `color-mix()`.
#[derive(Clone, Copy, Debug)]
pub struct Tints {
    pub diff_add: Hsla,
    pub diff_del: Hsla,
    pub diff_add_bg: Hsla,
    pub diff_add_mark: Hsla,
    pub diff_del_bg: Hsla,
    pub diff_del_mark: Hsla,
    pub diff_add_bar: Hsla,
    pub diff_del_bar: Hsla,
    pub diff_line_number: Hsla,
    pub placeholder: Option<Hsla>,
    pub q_card_bg: Hsla,
    pub q_card_border: Hsla,
    pub q_label: Hsla,
    pub fail_card_bg: Hsla,
    pub fail_card_border: Hsla,
    pub radio_border: Hsla,
    pub switch_track: Hsla,
    /// `--color-background`: background work.
    pub background: Hsla,
}

/// `--color-research` and the rest: the agent modes' tones, and a handoff doc's.
#[derive(Clone, Copy, Debug)]
pub struct Stages {
    pub research: Hsla,
    pub plan: Hsla,
    pub implement: Hsla,
    pub validate: Hsla,
    pub commit: Hsla,
    pub ship: Hsla,
    pub revise: Hsla,
    /// The `general` stage's tone.
    pub working: Hsla,
    pub handoff: Hsla,
}

impl Stages {
    pub fn of(mode: Mode) -> Self {
        match mode {
            Mode::Dark => Self::dark(),
            Mode::Light => Self::light(),
        }
    }

    pub fn dark() -> Self {
        Self {
            research: c(0x38bdf8),
            plan: c(0xfbbf24),
            implement: c(0x34d399),
            validate: c(0xa78bfa),
            commit: c(0x2dd4bf),
            ship: c(0x34d399),
            revise: c(0xc084fc),
            working: c(0x38bdf8),
            handoff: c(0xfb923c),
        }
    }

    pub fn light() -> Self {
        Self {
            research: c(0x0284c7),
            plan: c(0xb45309),
            implement: c(0x047857),
            validate: c(0x6d28d9),
            commit: c(0x0f766e),
            ship: c(0x047857),
            revise: c(0x7e22ce),
            working: c(0x0284c7),
            handoff: c(0xc2410c),
        }
    }
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

impl Tokens {
    pub fn dark() -> Self {
        Self {
            surface: c(ground::DARK.surface),
            surface_2: c(ground::DARK.surface_2),
            panel: c(ground::DARK.panel),
            panel_2: c(ground::DARK.panel_2),
            edge: c(ground::DARK.edge),
            edge_2: c(0x232327),
            line_strong: c(0x3a3a40),
            ink: c(0xececee),
            ink_2: c(0xc6c6cb),
            ink_dim: c(0x9a9aa3),
            ink_4: c(0x6f6f78),
            accent: c(0xececee),
            accent_hover: c(0xffffff),
            accent_ink: c(0x111113),
            accent_soft: c(0x27272c),
            link: c(0x5b9dff),
            focus: c(0x5b9dff),
            info: c(0x5b9dff),
            ok: c(0x57c23a),
            warn: c(0xf2b92f),
            warn_ink: c(0xf2b92f),
            bad: c(0xff4d68),
            bad_ink: c(0xff7389),
            danger_ink: gpui::white(),
            diff_add: c(0x6ccf45),
            diff_del: c(0xff7389),
            brand: c(0x60a5fa),
            brand_soft: c(0x7dd3fc),
            attention: c(0xd4a056),
            handoff: c(0xfb923c),
            ship: c(0x34d399),
            commit: Stages::dark().commit,
            stages: Stages::dark(),
            folder_stages: Stages::dark(),
            nebula: Nebula::of(hex7(NEBULA_DARK)),
            tints: Tints {
                diff_add: c(0x6ccf45),
                diff_del: c(0xff7389),
                diff_add_bg: c(0x57c23a).opacity(0.11),
                diff_add_mark: c(0x57c23a).opacity(0.26),
                diff_del_bg: c(0xff4d68).opacity(0.11),
                diff_del_mark: c(0xff4d68).opacity(0.26),
                diff_add_bar: c(0x22bb22),
                diff_del_bar: c(0xee4433),
                diff_line_number: c(0x9a9aa3).opacity(0.7),
                placeholder: None,
                q_card_bg: c(0x1d1a11),
                q_card_border: c(0x4a3d1d),
                q_label: c(0xf2c14e),
                fail_card_bg: c(0x211315),
                fail_card_border: c(0x5a2330),
                radio_border: c(0x48484f),
                switch_track: c(ground::DARK.panel).blend(c(0x9a9aa3).opacity(0.55)),
                background: c(0xa78bfa),
            },
            critters: Critters::set(CRITTERS_DARK),
            cursor: Cursor::of(c(0xececee), c(0xececee), c(0x6f6f78)),
        }
    }

    pub fn light() -> Self {
        Self {
            surface: c(ground::LIGHT.surface),
            surface_2: c(ground::LIGHT.surface_2),
            panel: c(ground::LIGHT.panel),
            panel_2: c(ground::LIGHT.panel_2),
            edge: c(ground::LIGHT.edge),
            edge_2: c(0xf0f0f0),
            line_strong: c(0xe9e9e9),
            ink: c(0x111111),
            ink_2: c(0x303030),
            ink_dim: c(0x5e5e5e),
            ink_4: c(0x8a8a8a),
            accent: c(0x111111),
            accent_hover: c(0x000000),
            accent_ink: c(0xffffff),
            accent_soft: c(0xf0f0f0),
            link: c(0x206eec),
            focus: c(0x206eec),
            info: c(0x206eec),
            ok: c(0x368813),
            warn: c(0xe0a400),
            warn_ink: c(0x7a5a00),
            bad: c(0xef0028),
            bad_ink: c(0xb80020),
            danger_ink: gpui::white(),
            diff_add: c(0x2c6f10),
            diff_del: c(0xc4001f),
            brand: c(0x1d4ed8),
            brand_soft: c(0x7c3aed),
            attention: c(0xb45309),
            handoff: c(0xc2410c),
            ship: c(0x047857),
            commit: Stages::light().commit,
            stages: Stages::light(),
            folder_stages: Stages::light(),
            nebula: Nebula::of(hex7(NEBULA_LIGHT)),
            tints: Tints::light(),
            critters: Critters::set(CRITTERS_LIGHT),
            cursor: Cursor::of(c(0x111111), c(0x111111), c(0x8a8a8a)),
        }
    }

    pub fn is_light(&self) -> bool {
        self.panel.l > self.ink.l
    }

    pub fn art_accent(&self) -> Hsla {
        let hue = [self.accent, self.brand]
            .into_iter()
            .find(|c| has_colour(*c))
            .unwrap_or(self.ink);
        legible(hue, self.surface, self.ink)
    }

    pub fn shade(&self, shade: Shade) -> Hsla {
        match shade {
            Shade::Surface => self.surface,
            Shade::Surface2 => self.surface_2,
            Shade::Panel => self.panel,
            Shade::Panel2 => self.panel_2,
            Shade::Edge => self.edge,
        }
    }

    pub fn ground(&self, ground: Ground) -> Hsla {
        self.shade(ground.shade())
    }

    pub fn fill(&self, ground: Ground) -> Hsla {
        self.shade(ground.fill())
    }

    pub fn for_mode(mode: Mode) -> Self {
        match mode {
            Mode::Dark => Self::dark(),
            Mode::Light => Self::light(),
        }
    }

    pub fn volt(mode: Mode) -> Self {
        match mode {
            Mode::Dark => Self::volt_dark(),
            Mode::Light => Self::volt_light(),
        }
    }

    pub fn volt_dark() -> Self {
        VOLT_DARK.tokens()
    }

    pub fn volt_light() -> Self {
        VOLT_LIGHT.tokens()
    }
}

struct VoltSpec {
    shades: ground::Shades,
    edge_2: u32,
    line_strong: u32,
    ink: u32,
    ink_2: u32,
    ink_dim: u32,
    ink_4: u32,
    accent: u32,
    accent_hover: u32,
    accent_ink: u32,
    info: u32,
    ok: u32,
    warn: u32,
    warn_ink: u32,
    bad: u32,
    bad_ink: u32,
    danger_ink: u32,
    diff_add: u32,
    diff_del: u32,
    brand: u32,
    brand_soft: u32,
    attention: u32,
    handoff: u32,
    ship: u32,
    commit: u32,
    plan: u32,
    implement: u32,
    validate: u32,
    revise: u32,
    background: u32,
    q_card_bg: u32,
    q_card_border: u32,
    q_label: u32,
    fail_card_bg: u32,
    fail_card_border: u32,
    radio_border: u32,
    switch_track: u32,
    nebula: [u32; 7],
    critters: [u32; 8],
}

const VOLT_DARK: VoltSpec = VoltSpec {
    shades: ground::VOLT_DARK,
    edge_2: 0x1c2022,
    line_strong: 0x2f3437,
    ink: 0xf1f1ec,
    ink_2: 0xced0cd,
    ink_dim: 0x9a9e9f,
    ink_4: 0x797c7d,
    accent: 0x61d6ff,
    accent_hover: 0x7dddff,
    accent_ink: 0x08090a,
    info: 0x7eafca,
    ok: 0x93ca9e,
    warn: 0xd8be85,
    warn_ink: 0xd8be85,
    bad: 0xd88382,
    bad_ink: 0xd88382,
    danger_ink: 0x08090a,
    diff_add: 0x93ca9e,
    diff_del: 0xd88382,
    brand: 0xb7a5cd,
    brand_soft: 0xa4ccd6,
    attention: 0xd8be85,
    handoff: 0xdba980,
    ship: 0x93ca9e,
    commit: 0x7eafca,
    plan: 0xd8be85,
    implement: 0x61d6ff,
    validate: 0xb7a5cd,
    revise: 0xb7a5cd,
    background: 0xb7a5cd,
    q_card_bg: 0x191a17,
    q_card_border: 0x464031,
    q_label: 0xd8be85,
    fail_card_bg: 0x191617,
    fail_card_border: 0x462f30,
    radio_border: 0x626566,
    switch_track: 0x626566,
    nebula: [
        0x15181a, 0x08090a, 0x61d6ff, 0x7eafca, 0xb7a5cd, 0xa4ccd6, 0x8cbee6,
    ],
    critters: [
        0x7ab6c5, 0x93acd4, 0xb4a1cc, 0xcb9ab1, 0xd09d8f, 0xbea87c, 0x8eb795, 0xa5acb2,
    ],
};

const VOLT_LIGHT: VoltSpec = VoltSpec {
    shades: ground::VOLT_LIGHT,
    edge_2: 0xeaeced,
    line_strong: 0xc7cbcd,
    ink: 0x121414,
    ink_2: 0x2e3132,
    ink_dim: 0x575c5f,
    ink_4: 0x696c6e,
    accent: 0x0a6888,
    accent_hover: 0x09607d,
    accent_ink: 0xffffff,
    info: 0x3b677d,
    ok: 0x366340,
    warn: 0x865525,
    warn_ink: 0x795a26,
    bad: 0x9a4545,
    bad_ink: 0x904141,
    danger_ink: 0xffffff,
    diff_add: 0x366340,
    diff_del: 0x9a4545,
    brand: 0x6a5583,
    brand_soft: 0x355f6a,
    attention: 0x865525,
    handoff: 0x885531,
    ship: 0x366340,
    commit: 0x365f73,
    plan: 0x865525,
    implement: 0x0a6888,
    validate: 0x6a5583,
    revise: 0x6a5583,
    background: 0x66517d,
    q_card_bg: 0xfcf8ef,
    q_card_border: 0xeed8a8,
    q_label: 0x735524,
    fail_card_bg: 0xf9f4f4,
    fail_card_border: 0xe3cbcb,
    radio_border: 0x818587,
    switch_track: 0x818587,
    nebula: [
        0xeceeef, 0xf5f6f6, 0x0a6888, 0x3b677d, 0x6a5583, 0x355f6a, 0x3b658e,
    ],
    critters: [
        0x388090, 0x5a75a1, 0x7f6998, 0x96627b, 0x9b6456, 0x89713e, 0x53815d, 0x6f757b,
    ],
};

impl VoltSpec {
    fn tokens(&self) -> Tokens {
        let panel = hex3(self.shades.panel);
        let accent = hex3(self.accent);
        let accent_soft = mix(accent, panel, 0.08);
        let ink_4 = c(self.ink_4);
        let light = c(self.shades.panel).l > c(self.ink).l;
        let (diff_add_bg, diff_add_mark, diff_del_bg, diff_del_mark) = if light {
            (
                c(0x3cd674).opacity(0.16),
                c(0x3cd674).opacity(0.28),
                c(0xff8086).opacity(0.16),
                c(0xff8086).opacity(0.17),
            )
        } else {
            (
                c(self.ok).opacity(0.11),
                c(self.ok).opacity(0.26),
                c(self.bad).opacity(0.11),
                c(self.bad).opacity(0.26),
            )
        };
        let stages = Stages {
            research: c(self.info),
            plan: c(self.plan),
            implement: c(self.implement),
            validate: c(self.validate),
            commit: c(self.commit),
            ship: c(self.ship),
            revise: c(self.revise),
            working: c(self.info),
            handoff: c(self.handoff),
        };
        let tints = Tints {
            diff_add: c(self.diff_add),
            diff_del: c(self.diff_del),
            diff_add_bg,
            diff_add_mark,
            diff_del_bg,
            diff_del_mark,
            diff_add_bar: c(self.ok),
            diff_del_bar: c(self.bad),
            diff_line_number: if light {
                c(self.ink_dim)
            } else {
                c(self.ink_dim).opacity(0.7)
            },
            placeholder: light.then_some(ink_4),
            q_card_bg: c(self.q_card_bg),
            q_card_border: c(self.q_card_border),
            q_label: c(self.q_label),
            fail_card_bg: c(self.fail_card_bg),
            fail_card_border: c(self.fail_card_border),
            radio_border: c(self.radio_border),
            switch_track: c(self.switch_track),
            background: c(self.background),
        };
        Tokens {
            surface: c(self.shades.surface),
            surface_2: c(self.shades.surface_2),
            panel: c(self.shades.panel),
            panel_2: c(self.shades.panel_2),
            edge: c(self.shades.edge),
            edge_2: c(self.edge_2),
            line_strong: c(self.line_strong),
            ink: c(self.ink),
            ink_2: c(self.ink_2),
            ink_dim: c(self.ink_dim),
            ink_4,
            accent: c(self.accent),
            accent_hover: c(self.accent_hover),
            accent_ink: c(self.accent_ink),
            accent_soft: rgb3(accent_soft),
            link: c(self.accent),
            focus: c(self.accent),
            info: c(self.info),
            ok: c(self.ok),
            warn: c(self.warn),
            warn_ink: c(self.warn_ink),
            bad: c(self.bad),
            bad_ink: c(self.bad_ink),
            danger_ink: c(self.danger_ink),
            diff_add: c(self.diff_add),
            diff_del: c(self.diff_del),
            brand: c(self.brand),
            brand_soft: c(self.brand_soft),
            attention: c(self.attention),
            handoff: c(self.handoff),
            ship: c(self.ship),
            commit: c(self.commit),
            stages,
            folder_stages: stages,
            nebula: Nebula::of(hex7(self.nebula)),
            tints,
            critters: Critters::set(self.critters),
            cursor: Cursor::of(c(self.accent), c(self.ink), ink_4),
        }
    }
}

/// The tokens a palette sets; the rest are `index.css`'s base derivations, or `html.light`'s
/// literals for a light palette (named themes and Omarchy).
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub surface: [u8; 3],
    pub panel: [u8; 3],
    pub panel_2: [u8; 3],
    pub edge: [u8; 3],
    pub ink: [u8; 3],
    pub ink_dim: [u8; 3],
    pub accent: [u8; 3],
    pub accent_ink: [u8; 3],
    pub ok: [u8; 3],
    pub warn: [u8; 3],
    pub bad: [u8; 3],
    pub brand: [u8; 3],
    pub brand_soft: [u8; 3],
    /// `--color-nebula-bg-0`, `-bg-1`, then `-1` to `-5`.
    pub nebula: [[u8; 3]; 7],
}

/// `color-mix(in srgb, a p, b)`.
pub fn mix(a: [u8; 3], b: [u8; 3], p: f32) -> [u8; 3] {
    let channel = |i: usize| (a[i] as f32 * p + b[i] as f32 * (1.0 - p)).round() as u8;
    [channel(0), channel(1), channel(2)]
}

fn rgb3(c: [u8; 3]) -> Hsla {
    rgb(u32::from_be_bytes([0, c[0], c[1], c[2]])).into()
}

const fn hex3(v: u32) -> [u8; 3] {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

const fn palette(v: [u32; 13], nebula: [u32; 7]) -> Palette {
    Palette {
        surface: hex3(v[0]),
        panel: hex3(v[1]),
        panel_2: hex3(v[2]),
        edge: hex3(v[3]),
        ink: hex3(v[4]),
        ink_dim: hex3(v[5]),
        accent: hex3(v[6]),
        accent_ink: hex3(v[7]),
        ok: hex3(v[8]),
        warn: hex3(v[9]),
        bad: hex3(v[10]),
        brand: hex3(v[11]),
        brand_soft: hex3(v[12]),
        nebula: hex7(nebula),
    }
}

/// `html.claude`, `html.cobalt`, `html.matrix` and `html.solarized` over the base palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    Claude,
    Cobalt,
    Matrix,
    Solarized,
}

impl Named {
    pub fn palette(self) -> Palette {
        match self {
            // Claude's edge is rgba(245, 244, 238, 0.1), flattened over its panel.
            Self::Claude => palette(
                [
                    0x1f1e1d, 0x262624, 0x2a2926, 0x3a3a37, 0xf5f4ee, 0xb0a89a, 0xd97757, 0x0c0c0c,
                    0x8fb579, 0xd4a056, 0xef5350, 0x5ba3a0, 0xc89a78,
                ],
                [
                    0x252019, 0x171410, 0x5ba3a0, 0x8fb579, 0xc89a78, 0xd4a056, 0xd97757,
                ],
            ),
            Self::Cobalt => palette(
                [
                    0x193549, 0x1f4662, 0x234a6a, 0x4a7ba8, 0xe1efff, 0xaacdee, 0x66c4ff, 0x0c0c0c,
                    0xa5ff90, 0xff9d00, 0xef5350, 0xffc600, 0x9effff,
                ],
                [
                    0x1c3a55, 0x102538, 0x9effff, 0x66c4ff, 0x5b8aff, 0x7d6bff, 0xa06bff,
                ],
            ),
            Self::Matrix => palette(
                [
                    0x050905, 0x0d130d, 0x161e16, 0x2a322a, 0xc8cdc4, 0x8b918a, 0x3fb950, 0x0c0c0c,
                    0x7ee787, 0xd4ec78, 0xef5350, 0x56d364, 0xaff5b4,
                ],
                [
                    0x0c150c, 0x050a05, 0xaff5b4, 0x7ee787, 0x56d364, 0x3fb950, 0x2ea043,
                ],
            ),
            Self::Solarized => palette(
                [
                    0x002b36, 0x073642, 0x0a4756, 0x1c5566, 0xc3cdcd, 0xa3b1b1, 0xcb4b16, 0xffffff,
                    0x2aa198, 0xd33682, 0xef5350, 0x268bd2, 0x6c71c4,
                ],
                [
                    0x04313e, 0x002028, 0x2aa198, 0x268bd2, 0x6c71c4, 0xa05cbf, 0xd33682,
                ],
            ),
        }
    }
}

impl Tints {
    /// `html.light`'s literals, which every light palette takes.
    fn light() -> Self {
        Self {
            diff_add: c(0x2c6f10),
            diff_del: c(0xc4001f),
            diff_add_bg: c(0x368813).opacity(0.11),
            diff_add_mark: c(0x368813).opacity(0.26),
            diff_del_bg: c(0xef0028).opacity(0.11),
            diff_del_mark: c(0xef0028).opacity(0.26),
            diff_add_bar: c(0x22bb22),
            diff_del_bar: c(0xee4433),
            diff_line_number: c(0x5e5e5e).opacity(0.7),
            placeholder: None,
            q_card_bg: c(0xfffdf5),
            q_card_border: c(0xf0e2b4),
            q_label: c(0x7a5a00),
            fail_card_bg: c(0xfff7f8),
            fail_card_border: c(0xf6c9d1),
            radio_border: c(0xc9c9c9),
            switch_track: c(ground::LIGHT.panel).blend(c(0x5e5e5e).opacity(0.267)),
            background: c(0x6d28d9),
        }
    }

    /// The base derivations, for a dark named palette or Omarchy.
    fn derived(p: &Palette) -> Self {
        Self {
            diff_add: rgb3(p.ok),
            diff_del: rgb3(p.bad),
            diff_add_bg: rgb3(p.ok).opacity(0.11),
            diff_add_mark: rgb3(p.ok).opacity(0.26),
            diff_del_bg: rgb3(p.bad).opacity(0.11),
            diff_del_mark: rgb3(p.bad).opacity(0.26),
            diff_add_bar: c(0x22bb22),
            diff_del_bar: c(0xee4433),
            diff_line_number: rgb3(p.ink_dim).opacity(0.7),
            placeholder: None,
            q_card_bg: rgb3(mix(p.warn, p.panel, 0.06)),
            q_card_border: rgb3(mix(p.warn, p.panel, 0.28)),
            q_label: readable(p.warn, p),
            fail_card_bg: rgb3(mix(p.bad, p.panel, 0.06)),
            fail_card_border: rgb3(mix(p.bad, p.panel, 0.28)),
            radio_border: rgb3(p.ink_dim).opacity(0.5),
            switch_track: rgb3(p.panel).blend(rgb3(p.ink_dim).opacity(0.55)),
            background: c(0xa78bfa),
        }
    }
}

impl Tokens {
    pub fn derived(p: &Palette, light: bool) -> Self {
        let bad = if light { hex3(0xef0028) } else { p.bad };
        let [
            accent_hover,
            accent_soft,
            info,
            warn_ink,
            bad_ink,
            attention,
        ] = if light {
            [
                [0, 0, 0],
                mix(p.accent, p.panel, 0.063),
                hex3(0x206eec),
                hex3(0x7a5a00),
                hex3(0xb80020),
                hex3(0xb45309),
            ]
        } else {
            [
                mix(p.accent, p.panel, 0.90),
                mix(p.accent, p.panel, 0.15),
                p.brand,
                p.warn,
                bad,
                hex3(0xd4a056),
            ]
        };
        let stages = Stages::of(if light { Mode::Light } else { Mode::Dark });
        Self {
            surface: rgb3(p.surface),
            surface_2: rgb3(p.panel_2),
            panel: rgb3(p.panel),
            panel_2: rgb3(p.panel_2),
            edge: rgb3(p.edge),
            edge_2: rgb3(mix(p.edge, p.panel, 0.68)),
            line_strong: rgb3(p.edge),
            ink: rgb3(p.ink),
            ink_2: rgb3(mix(p.ink, p.ink_dim, 0.60)),
            ink_dim: rgb3(p.ink_dim),
            ink_4: rgb3(mix(p.ink_dim, p.panel, 0.725)),
            accent: rgb3(p.accent),
            accent_hover: rgb3(accent_hover),
            accent_ink: rgb3(p.accent_ink),
            accent_soft: rgb3(accent_soft),
            link: rgb3(info),
            focus: rgb3(info),
            info: rgb3(info),
            ok: rgb3(p.ok),
            warn: rgb3(p.warn),
            warn_ink: readable(warn_ink, p),
            bad: rgb3(bad),
            bad_ink: readable(bad_ink, p),
            diff_add: rgb3(p.ok),
            diff_del: rgb3(bad),
            brand: rgb3(p.brand),
            brand_soft: rgb3(p.brand_soft),
            // A palette sets neither `--color-ship` nor `--color-commit`.
            commit: stages.commit,
            attention: rgb3(attention),
            handoff: rgb3(hex3(if light { 0xc2410c } else { 0xfb923c })),
            stages,
            folder_stages: stages,
            nebula: Nebula::of(p.nebula),
            tints: if light {
                Tints {
                    diff_add_bg: rgb3(p.ok).opacity(0.11),
                    diff_add_mark: rgb3(p.ok).opacity(0.26),
                    diff_del_bg: rgb3(bad).opacity(0.11),
                    diff_del_mark: rgb3(bad).opacity(0.26),
                    diff_line_number: rgb3(p.ink_dim).opacity(0.7),
                    switch_track: rgb3(p.panel).blend(rgb3(p.ink_dim).opacity(0.267)),
                    ..Tints::light()
                }
            } else {
                Tints::derived(p)
            },
            critters: Critters::of(
                p.nebula[2..]
                    .iter()
                    .chain([&p.brand, &p.brand_soft])
                    .map(|hue| rgb3(*hue)),
                rgb3(p.panel),
                rgb3(p.ink),
            ),
            cursor: Cursor::of(
                rgb3(p.accent),
                rgb3(p.ink),
                rgb3(mix(p.ink_dim, p.panel, 0.725)),
            ),
            ..if light { Self::light() } else { Self::dark() }
        }
    }
}

/// `#rrggbb`, for state dumps.
pub fn rgb_hex(c: Hsla) -> String {
    let c = c.to_rgb();
    let byte = |v: f32| (v * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

struct Current(Mode, Tokens, u64);
impl Global for Current {}

/// Installs `t` under `mode` and points gpui-component's theme at the same tokens, so its chrome matches.
pub fn install(mode: Mode, t: Tokens, cx: &mut App) {
    code::register_aliases();
    let generation = cx
        .try_global::<Current>()
        .map_or(1, |c| c.2.wrapping_add(1));
    cx.set_global(Current(mode, t, generation));
    Theme::change(
        match mode {
            Mode::Dark => ThemeMode::Dark,
            Mode::Light => ThemeMode::Light,
        },
        None,
        cx,
    );
    Theme::update(cx, |theme| {
        theme.font_family = crate::fonts::sans().family.into();
        theme.mono_font_family = crate::fonts::mono().family.into();
        let colors = &mut theme.colors;
        colors.background = t.surface;
        colors.foreground = t.ink;
        colors.border = t.edge;
        colors.title_bar = t.surface;
        colors.title_bar_border = t.edge;
        colors.window_border = t.edge;
        colors.popover = t.panel;
        colors.popover_foreground = t.ink;
        colors.primary = t.accent;
        colors.primary_active = t.accent_hover;
        colors.primary_foreground = t.accent_ink;
        colors.primary_hover = t.accent_hover;
        colors.button_primary = t.accent;
        colors.button_primary_active = t.accent_hover;
        colors.button_primary_foreground = t.accent_ink;
        colors.button_primary_hover = t.accent_hover;
        colors.muted = t.panel_2;
        colors.muted_foreground = t.ink_dim;
        // WHY: `Desktop` paints the dialog and sheet scrim over the full visible frame so
        // `gpui-pre`'s `anchored()` cannot leave an undimmed 20px strip at fractional scales.
        colors.overlay = gpui::transparent_black();
        theme.highlight_theme = code::highlight_theme(mode, &t);
    });
}

pub fn mode(cx: &App) -> Mode {
    cx.try_global::<Current>().map_or(Mode::Dark, |c| c.0)
}

/// The installed mode's tokens; dark before `install`.
pub fn tokens(cx: &App) -> Tokens {
    cx.try_global::<Current>()
        .map_or_else(Tokens::dark, |c| c.1)
}

pub fn generation(cx: &App) -> u64 {
    cx.try_global::<Current>().map_or(0, |c| c.2)
}

pub fn dialog_scrim(cx: &App) -> Hsla {
    tokens(cx).surface.opacity(0.7)
}

/// `--tour-scrim`: the dim over everything a tour step isn't pointing at, and under a drawer.
pub fn scrim(cx: &App) -> Hsla {
    match mode(cx) {
        Mode::Dark => rgba(0x0000006b).into(),
        Mode::Light => rgba(0x11111129).into(),
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameTheme {
    pub frame: u64,
    pub mode: &'static str,
    pub choice: &'static str,
    pub resolved: &'static str,
    pub connected: bool,
    pub has_bootstrap: bool,
    pub surface: String,
    pub panel: String,
    pub ink: String,
    pub accent: String,
    pub component_bg: String,
    pub component_fg: String,
    pub component_primary: String,
    pub highlight_keyword: Option<String>,
    pub terminal_bg: String,
    pub terminal_fg: String,
    pub painted_graph_backdrop_surface: Option<String>,
    pub painted_first_run_art_ink: Option<String>,
    pub painted_terminal_bg: Option<String>,
    pub painted_terminal_fg: Option<String>,
    pub painted_terminal_cursor: Option<String>,
    pub painted_terminal_ansi_blue: Option<String>,
    pub painted_diff_ink: Option<String>,
    pub painted_diff_keyword: Option<String>,
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
#[derive(Default)]
struct FrameLog(Vec<FrameTheme>);

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
impl Global for FrameLog {}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub struct FrameContext {
    pub frame: u64,
    pub choice: &'static str,
    pub resolved: &'static str,
    pub connected: bool,
    pub has_bootstrap: bool,
    pub terminal_bg: String,
    pub terminal_fg: String,
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn begin_frame_theme(ctx: FrameContext, cx: &mut App) {
    let m = match mode(cx) {
        Mode::Dark => "dark",
        Mode::Light => "light",
    };
    let t = tokens(cx);
    let comp = Theme::global(cx);
    let entry = FrameTheme {
        frame: ctx.frame,
        mode: m,
        choice: ctx.choice,
        resolved: ctx.resolved,
        connected: ctx.connected,
        has_bootstrap: ctx.has_bootstrap,
        surface: rgb_hex(t.surface),
        panel: rgb_hex(t.panel),
        ink: rgb_hex(t.ink),
        accent: rgb_hex(t.accent),
        component_bg: rgb_hex(comp.colors.background),
        component_fg: rgb_hex(comp.colors.foreground),
        component_primary: rgb_hex(comp.colors.primary),
        highlight_keyword: comp
            .highlight_theme
            .style("keyword")
            .and_then(|s| s.color)
            .map(rgb_hex),
        terminal_bg: ctx.terminal_bg,
        terminal_fg: ctx.terminal_fg,
        painted_graph_backdrop_surface: None,
        painted_first_run_art_ink: None,
        painted_terminal_bg: None,
        painted_terminal_fg: None,
        painted_terminal_cursor: None,
        painted_terminal_ansi_blue: None,
        painted_diff_ink: None,
        painted_diff_keyword: None,
    };
    let log = cx.default_global::<FrameLog>();
    if log.0.len() >= 512 {
        log.0.remove(0);
    }
    log.0.push(entry);
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn note_graph_backdrop(surface: Hsla, cx: &mut App) {
    if let Some(last) = cx.default_global::<FrameLog>().0.last_mut() {
        last.painted_graph_backdrop_surface = Some(rgb_hex(surface));
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn note_first_run_art(ink: Hsla, cx: &mut App) {
    if let Some(last) = cx.default_global::<FrameLog>().0.last_mut() {
        last.painted_first_run_art_ink = Some(rgb_hex(ink));
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn note_terminal_paint(bg: Hsla, fg: Hsla, cursor: Hsla, ansi_blue: Hsla, cx: &mut App) {
    if let Some(last) = cx.default_global::<FrameLog>().0.last_mut() {
        last.painted_terminal_bg = Some(rgb_hex(bg));
        last.painted_terminal_fg = Some(rgb_hex(fg));
        last.painted_terminal_cursor = Some(rgb_hex(cursor));
        last.painted_terminal_ansi_blue = Some(rgb_hex(ansi_blue));
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn note_diff_paint(ink: Hsla, keyword: Option<Hsla>, cx: &mut App) {
    if let Some(last) = cx.default_global::<FrameLog>().0.last_mut() {
        last.painted_diff_ink = Some(rgb_hex(ink));
        last.painted_diff_keyword = keyword.map(rgb_hex);
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn frame_themes(cx: &App) -> Vec<FrameTheme> {
    cx.try_global::<FrameLog>()
        .map_or_else(Vec::new, |log| log.0.clone())
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn clear_frame_themes(cx: &mut App) {
    cx.default_global::<FrameLog>().0.clear();
}

pub fn focus_ring(t: &Tokens) -> Hsla {
    focus_ring_for(t, t.accent)
}

pub fn ship_focus_ring(t: &Tokens) -> Hsla {
    focus_ring_for(t, t.ship)
}

fn focus_ring_for(t: &Tokens, base: Hsla) -> Hsla {
    const CONTRAST: f32 = 3.0;
    let grounds = [
        t.surface,
        t.panel,
        t.panel_2,
        t.tints.q_card_bg,
        t.tints.fail_card_bg,
        t.accent_soft,
        t.panel.blend(t.accent.opacity(0.1)),
    ];
    let passes = |c: Hsla| grounds.iter().all(|g| contrast(c, *g) >= CONTRAST);
    if passes(base) {
        return base;
    }
    let end = if t.is_light() { 0.0 } else { 1.0 };
    toward(base, end, passes).unwrap_or(t.ink)
}

pub fn disabled_fill(t: &Tokens) -> Hsla {
    t.edge
}

pub fn disabled_ink(t: &Tokens) -> Hsla {
    const CONTRAST: f32 = 3.5;
    let fill = disabled_fill(t);
    if contrast(t.ink_dim, fill) >= CONTRAST {
        return t.ink_dim;
    }
    let end = if t.is_light() { 0.0 } else { 1.0 };
    toward(t.ink_dim, end, |c| contrast(c, fill) >= CONTRAST).unwrap_or(t.ink)
}
