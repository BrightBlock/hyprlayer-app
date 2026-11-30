//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! Only gpui-component's bundled Lucide subset is embedded, so a new key must name one of those.

use crate::scale::zpx;
use gpui::{Rems, Styled};
use gpui_component::{Icon, IconName};

pub use gpui_kit_assets::Assets;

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
    Folder,
    Home,
    Info,
    Lead,
    Library,
    Loading,
    More,
    Pin,
    Restore,
    Retry,
    Run,
    Search,
    Server,
    Settings,
    Sidebar,
    Stop,
    Warning,
    Appearance,
    Decrease,
    External,
    Goal,
    Increase,
    Keyboard,
    Notifications,
    Plugin,
    Sliders,
    Hidden,
    Visible,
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
    pub fn px(self) -> Rems {
        zpx(match self {
            Self::Xs => 12.0,
            Self::Sm => 14.0,
            Self::Md => 16.0,
            Self::Rail => 18.0,
            Self::Lg => 24.0,
        })
    }
}

impl Key {
    fn glyph(self) -> IconName {
        match self {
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
            Self::Home => IconName::LayoutDashboard,
            Self::Info => IconName::Info,
            Self::Lead => IconName::CircleUser,
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::More => IconName::Ellipsis,
            Self::Pin => IconName::Star,
            Self::Restore => IconName::Undo2,
            Self::Retry => IconName::RotateCw,
            Self::Run => IconName::Play,
            Self::Search => IconName::Search,
            Self::Server => IconName::HardDrive,
            Self::Settings => IconName::Settings,
            Self::Sidebar => IconName::PanelLeft,
            Self::Stop => IconName::Square,
            Self::Warning => IconName::TriangleAlert,
            Self::Appearance => IconName::Palette,
            Self::Decrease => IconName::Minus,
            Self::External => IconName::ExternalLink,
            Self::Goal => IconName::CircleCheck,
            Self::Increase => IconName::Plus,
            Self::Keyboard => IconName::CaseSensitive,
            Self::Notifications => IconName::Bell,
            Self::Plugin => IconName::Cpu,
            Self::Sliders => IconName::Settings2,
            Self::Hidden => IconName::EyeOff,
            Self::Visible => IconName::Eye,
        }
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    Icon::new(key.glyph()).size(size.px())
}
