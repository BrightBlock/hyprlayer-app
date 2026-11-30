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
    Attachment,
    Branch,
    Check,
    ChevronDown,
    ChevronRight,
    Close,
    Console,
    Copy,
    Delete,
    Device,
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
    Permissions,
    Pin,
    Pull,
    Question,
    Queued,
    Restore,
    Retry,
    Review,
    Rewind,
    Run,
    Search,
    Send,
    Server,
    Settings,
    Sidebar,
    Stop,
    Trash,
    Warning,
    Appearance,
    Decrease,
    External,
    Increase,
    Keyboard,
    Notifications,
    Plugin,
    Sliders,
    Hidden,
    Visible,
    Stepper,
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

/// Lucide's lock and trash, which the embedded subset lacks.
const LOCK: &[u8] = include_bytes!("../assets/icons/lock.svg");
const TRASH: &[u8] = include_bytes!("../assets/icons/trash.svg");

impl Key {
    fn glyph(self) -> Icon {
        let name = match self {
            Self::Add => IconName::Plus,
            Self::Agents => IconName::Bot,
            Self::Archive => IconName::Inbox,
            Self::ArrowDown => IconName::ArrowDown,
            Self::ArrowUp => IconName::ArrowUp,
            // Lucide's Paperclip isn't in the embedded subset.
            Self::Attachment => IconName::File,
            Self::Branch => IconName::Network,
            Self::Check => IconName::Check,
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronRight => IconName::ChevronRight,
            Self::Close => IconName::Close,
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Delete => IconName::Delete,
            Self::Device => IconName::User,
            Self::Doc => IconName::FileText,
            // The bundled subset has no pen; `edit` opens a check's settings.
            Self::Edit => IconName::Settings2,
            Self::Folder => IconName::Folder,
            // No target glyph either; a goal loops until its checks pass.
            Self::Goal => IconName::RefreshCw,
            Self::Home => IconName::LayoutDashboard,
            Self::Info => IconName::Info,
            Self::Lead => IconName::CircleUser,
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::Lock => return Icon::default().data(LOCK),
            Self::Trash => return Icon::default().data(TRASH),
            Self::More => IconName::Ellipsis,
            Self::Permissions => IconName::CircleAlert,
            Self::Pin => IconName::Star,
            Self::Pull => IconName::ArrowDown,
            Self::Question => IconName::CircleAlert,
            Self::Queued => IconName::Inbox,
            Self::Restore => IconName::Undo2,
            Self::Retry => IconName::RotateCw,
            Self::Review => IconName::Eye,
            Self::Rewind => IconName::Undo2,
            Self::Run => IconName::Play,
            Self::Search => IconName::Search,
            Self::Send => IconName::ArrowRight,
            Self::Server => IconName::HardDrive,
            Self::Settings => IconName::Settings,
            Self::Sidebar => IconName::PanelLeft,
            Self::Stop => IconName::Square,
            Self::Warning => IconName::TriangleAlert,
            Self::Appearance => IconName::Palette,
            Self::Decrease => IconName::Minus,
            Self::External => IconName::ExternalLink,
            Self::Increase => IconName::Plus,
            Self::Keyboard => IconName::CaseSensitive,
            Self::Notifications => IconName::Bell,
            Self::Plugin => IconName::Cpu,
            Self::Sliders => IconName::Settings2,
            Self::Hidden => IconName::EyeOff,
            Self::Visible => IconName::Eye,
            Self::Stepper => IconName::ChevronsUpDown,
        };
        Icon::new(name)
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    key.glyph().size(size.px())
}
