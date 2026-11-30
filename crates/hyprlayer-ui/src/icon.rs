//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! gpui-component's bundled Lucide subset is embedded; a glyph outside it is vendored in
//! `assets/icons` and served by `Assets`.

use std::borrow::Cow;

use gpui::{px, AssetSource, Pixels, SharedString, Styled};
use gpui_component::{Icon, IconName};

/// Lucide glyphs the bundled subset lacks.
const VENDORED: [(&str, &[u8]); 4] = [
    ("icons/lock.svg", include_bytes!("../assets/icons/lock.svg")),
    (
        "icons/pen-line.svg",
        include_bytes!("../assets/icons/pen-line.svg"),
    ),
    (
        "icons/server.svg",
        include_bytes!("../assets/icons/server.svg"),
    ),
    ("icons/zap.svg", include_bytes!("../assets/icons/zap.svg")),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        match VENDORED.iter().find(|(p, _)| *p == path) {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        gpui_kit_assets::Assets.list(path)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Add,
    Agents,
    Archive,
    ArrowDown,
    ArrowUp,
    Branch,
    Check,
    ChevronDown,
    ChevronRight,
    Close,
    Console,
    Copy,
    Delete,
    Doc,
    Edit,
    Folder,
    Goal,
    Home,
    Info,
    Lead,
    Library,
    Loading,
    Lock,
    More,
    Pin,
    Prompt,
    Restore,
    Retry,
    Run,
    Search,
    Server,
    Settings,
    Star,
    Sidebar,
    Stop,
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

impl Key {
    fn vendored(self) -> Option<&'static str> {
        match self {
            Self::Lock => Some("icons/lock.svg"),
            Self::Prompt => Some("icons/zap.svg"),
            Self::Edit => Some("icons/pen-line.svg"),
            Self::Server => Some("icons/server.svg"),
            _ => None,
        }
    }

    fn glyph(self) -> IconName {
        match self {
            Self::Lock | Self::Prompt | Self::Edit | Self::Server => IconName::Info,
            Self::Add => IconName::Plus,
            Self::Agents => IconName::Bot,
            Self::Archive => IconName::Inbox,
            Self::ArrowDown => IconName::ArrowDown,
            Self::ArrowUp => IconName::ArrowUp,
            Self::Branch => IconName::Network,
            Self::Check => IconName::Check,
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronRight => IconName::ChevronRight,
            Self::Close => IconName::Close,
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Delete => IconName::Delete,
            Self::Doc => IconName::FileText,
            Self::Folder => IconName::Folder,
            // No target glyph either; a goal loops until its checks pass.
            Self::Goal => IconName::RefreshCw,
            Self::Home => IconName::LayoutDashboard,
            Self::Info => IconName::Info,
            Self::Lead => IconName::CircleUser,
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::More => IconName::EllipsisVertical,
            Self::Pin => IconName::Star,
            Self::Restore => IconName::Undo2,
            Self::Retry => IconName::RotateCw,
            Self::Run => IconName::Play,
            Self::Search => IconName::Search,
            Self::Settings => IconName::Settings,
            Self::Star => IconName::Star,
            Self::Sidebar => IconName::PanelLeft,
            Self::Stop => IconName::Square,
            Self::Warning => IconName::TriangleAlert,
        }
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    let icon = match key.vendored() {
        Some(path) => Icon::empty().path(path),
        None => Icon::new(key.glyph()),
    };
    icon.size(size.px())
}
