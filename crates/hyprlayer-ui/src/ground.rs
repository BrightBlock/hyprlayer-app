// WHY: free of gpui and of `crate::`, so `cargo xtask lint` compiles this file as its own module and
// checks the contrast of every pair in PAIRS against the same values the theme paints.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    Surface,
    Panel,
}

impl Ground {
    pub const ALL: [Self; 2] = [Self::Surface, Self::Panel];

    pub const fn shade(self) -> Shade {
        match self {
            Self::Surface => Shade::Surface,
            Self::Panel => Shade::Panel,
        }
    }

    pub const fn fill(self) -> Shade {
        match self {
            Self::Surface => Shade::Surface2,
            Self::Panel => Shade::Panel2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shade {
    Surface,
    Surface2,
    Panel,
    Panel2,
    Edge,
}

#[derive(Clone, Copy, Debug)]
pub struct Shades {
    pub surface: u32,
    pub surface_2: u32,
    pub panel: u32,
    pub panel_2: u32,
    pub edge: u32,
}

impl Shades {
    pub const fn of(&self, shade: Shade) -> u32 {
        match shade {
            Shade::Surface => self.surface,
            Shade::Surface2 => self.surface_2,
            Shade::Panel => self.panel,
            Shade::Panel2 => self.panel_2,
            Shade::Edge => self.edge,
        }
    }
}

pub const DARK: Shades = Shades {
    surface: 0x111113,
    surface_2: 0x222226,
    panel: 0x18181b,
    panel_2: 0x222226,
    edge: 0x2c2c31,
};

pub const LIGHT: Shades = Shades {
    surface: 0xf7f7f7,
    surface_2: 0xe9e9e9,
    panel: 0xffffff,
    panel_2: 0xf5f5f5,
    edge: 0xe9e9e9,
};

pub const VOLT_DARK: Shades = Shades {
    surface: 0x090a0b,
    surface_2: 0x17191b,
    panel: 0x0e1012,
    panel_2: 0x17191b,
    edge: 0x25282c,
};

pub const VOLT_LIGHT: Shades = Shades {
    surface: 0xf4f6f8,
    surface_2: 0xeaeef2,
    panel: 0xffffff,
    panel_2: 0xeef1f4,
    edge: 0xdfe4e9,
};

pub const THEMES: [(&str, Shades); 4] = [
    ("dark", DARK),
    ("light", LIGHT),
    ("volt-dark", VOLT_DARK),
    ("volt-light", VOLT_LIGHT),
];

#[derive(Clone, Copy, Debug)]
pub struct Paint {
    pub shade: Shade,
    pub alpha: f32,
}

pub const fn solid(shade: Shade) -> Paint {
    Paint { shade, alpha: 1.0 }
}

pub const fn over(shade: Shade, alpha: f32) -> Paint {
    Paint { shade, alpha }
}

pub const GHOST_HOVER: Paint = over(Shade::Edge, 0.6);
pub const GLASS: Paint = over(Shade::Panel, 0.75);

#[derive(Clone, Copy, Debug)]
pub struct Pair {
    pub control: &'static str,
    pub fill: Paint,
    pub ground: Paint,
}

const fn pair(control: &'static str, fill: Paint, ground: Paint) -> Pair {
    Pair {
        control,
        fill,
        ground,
    }
}

const fn on(control: &'static str, fill: Paint, ground: Ground) -> Pair {
    pair(control, fill, solid(ground.shade()))
}

// WHY: a fill composites over its ground, and a ground with alpha over the window's surface.
pub const PAIRS: &[Pair] = &[
    on(
        "fill on surface",
        solid(Ground::Surface.fill()),
        Ground::Surface,
    ),
    on("fill on panel", solid(Ground::Panel.fill()), Ground::Panel),
    on("ghost hover on surface", GHOST_HOVER, Ground::Surface),
    on("ghost hover on panel", GHOST_HOVER, Ground::Panel),
    pair(
        "selected pill on a surface track",
        solid(Shade::Panel),
        solid(Ground::Surface.fill()),
    ),
    pair(
        "selected pill on a panel track",
        solid(Shade::Panel),
        solid(Ground::Panel.fill()),
    ),
    pair(
        "dashboard glass card's fill",
        solid(Ground::Panel.fill()),
        GLASS,
    ),
];

// WHY: WCAG's 3:1 (SC 1.4.11) covers what is needed to identify a control, and every control here
// also has a border, a label or a weight change; the muted fills of both built-in themes sit at
// 1.07 to 1.36, dark included, which must not change. 1.05 rejects the 1.02 of #537's invisible
// rail tiles with room to spare and passes the faintest fill each theme shows on purpose.
pub const MIN_RATIO: f32 = 1.05;
