//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! A glyph gpui-component's bundled Lucide subset lacks is an SVG in `assets/glyph/`, copied
//! from Tauri's lucide-react or `BrandMark.tsx` and served by `art::Assets`.

use gpui::{px, Pixels, SharedString, Styled};
use gpui_component::{Icon, IconName, IconNamed};

pub use gpui_kit_assets::Assets;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Add,
    Agents,
    Archive,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Branch,
    Check,
    ChevronDown,
    ChevronRight,
    CirclePlus,
    /// Vendor mark from `BrandMark.tsx`, filled.
    Claude,
    Close,
    Console,
    Copy,
    Delete,
    Doc,
    Edit,
    Folder,
    Github,
    Goal,
    History,
    Home,
    Info,
    Lead,
    Library,
    Loading,
    More,
    /// Vendor mark from `BrandMark.tsx` (Codex), stroked.
    OpenAi,
    Pin,
    Restore,
    Retry,
    Run,
    Search,
    Server,
    Settings,
    Sidebar,
    Stop,
    Tool,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Xs,
    Sm,
    Md,
    Rail,
    Lg,
}

impl Size {
    pub fn px(self) -> Pixels {
        px(match self {
            Self::Xs => 12.0,
            Self::Sm => 14.0,
            Self::Md => 16.0,
            Self::Rail => 18.0,
            Self::Lg => 24.0,
        })
    }
}

const LAMBDA: &str = "glyph/lambda.svg";
const HISTORY: &str = "glyph/history.svg";
const WRENCH: &str = "glyph/wrench.svg";
const CIRCLE_PLUS: &str = "glyph/circle-plus.svg";
const CLAUDE: &str = "glyph/claude.svg";
const OPENAI: &str = "glyph/openai.svg";

pub(crate) const GLYPHS: &[(&str, &[u8])] = &[
    (LAMBDA, include_bytes!("../assets/glyph/lambda.svg")),
    (HISTORY, include_bytes!("../assets/glyph/history.svg")),
    (WRENCH, include_bytes!("../assets/glyph/wrench.svg")),
    (
        CIRCLE_PLUS,
        include_bytes!("../assets/glyph/circle-plus.svg"),
    ),
    (CLAUDE, include_bytes!("../assets/glyph/claude.svg")),
    (OPENAI, include_bytes!("../assets/glyph/openai.svg")),
];

enum Glyph {
    Kit(IconName),
    Asset(&'static str),
}

impl Key {
    fn glyph(self) -> Glyph {
        use Glyph::{Asset, Kit};
        match self {
            Self::Add => Kit(IconName::Plus),
            Self::Agents => Kit(IconName::Bot),
            Self::Archive => Kit(IconName::Inbox),
            Self::ArrowDown => Kit(IconName::ArrowDown),
            Self::ArrowLeft => Kit(IconName::ArrowLeft),
            Self::ArrowRight => Kit(IconName::ArrowRight),
            Self::ArrowUp => Kit(IconName::ArrowUp),
            Self::Branch => Kit(IconName::Network),
            Self::Check => Kit(IconName::Check),
            Self::ChevronDown => Kit(IconName::ChevronDown),
            Self::ChevronRight => Kit(IconName::ChevronRight),
            Self::CirclePlus => Asset(CIRCLE_PLUS),
            Self::Claude => Asset(CLAUDE),
            Self::Close => Kit(IconName::Close),
            Self::Console => Kit(IconName::SquareTerminal),
            Self::Copy => Kit(IconName::Copy),
            Self::Delete => Kit(IconName::Delete),
            Self::Doc => Kit(IconName::FileText),
            // The bundled subset has no pen; `edit` opens a check's settings.
            Self::Edit => Kit(IconName::Settings2),
            Self::Folder => Kit(IconName::Folder),
            Self::Github => Kit(IconName::Github),
            // No target glyph either; a goal loops until its checks pass.
            Self::Goal => Kit(IconName::RefreshCw),
            Self::History => Asset(HISTORY),
            Self::Home => Kit(IconName::LayoutDashboard),
            Self::Info => Kit(IconName::Info),
            Self::Lead => Asset(LAMBDA),
            Self::Library => Kit(IconName::BookOpen),
            Self::Loading => Kit(IconName::LoaderCircle),
            Self::More => Kit(IconName::Ellipsis),
            Self::OpenAi => Asset(OPENAI),
            Self::Pin => Kit(IconName::Star),
            Self::Restore => Kit(IconName::Undo2),
            Self::Retry => Kit(IconName::RotateCw),
            Self::Run => Kit(IconName::Play),
            Self::Search => Kit(IconName::Search),
            Self::Server => Kit(IconName::HardDrive),
            Self::Settings => Kit(IconName::Settings),
            Self::Sidebar => Kit(IconName::PanelLeft),
            Self::Stop => Kit(IconName::Square),
            Self::Tool => Asset(WRENCH),
            Self::Warning => Kit(IconName::TriangleAlert),
        }
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    Icon::default()
        .path(match key.glyph() {
            Glyph::Kit(name) => name.path(),
            Glyph::Asset(path) => SharedString::from(path),
        })
        .size(size.px())
}
