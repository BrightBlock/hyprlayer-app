//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! The app embeds gpui-component's bundled Lucide subset plus `Extra`'s glyphs, so a key outside
//! the subset adds its glyph to `Extra`.

use std::borrow::Cow;

use gpui::{AssetSource, Rems, SharedString, Styled};
use gpui_component::Icon;
use gpui_kit_assets::IconName;

use crate::scale::zpx;

gpui_kit_assets::icon_assets!(
    Extra,
    [
        ArrowUpRight,
        Braces,
        CircleCheck,
        Code,
        Download,
        Eraser,
        FolderOpen,
        FoldHorizontal,
        GitCommitHorizontal,
        GitPullRequest,
        Hammer,
        Image,
        Import,
        Layers,
        ListChecks,
        Lock,
        MessageSquare,
        PenLine,
        Puzzle,
        Rocket,
        Server,
        Share,
        Shield,
        Sparkle,
        Target,
        Trash,
        UnfoldHorizontal,
        Wrench,
        Zap,
    ]
);

/// The asset source the app runs with: gpui-component's bundle, then `Extra`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        match Extra.load(path)? {
            Some(svg) => Ok(Some(svg)),
            None => gpui_kit_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(gpui_kit_assets::Assets
            .list(path)?
            .into_iter()
            .chain(Extra.list(path)?)
            .collect())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Add,
    Agents,
    Appearance,
    Archive,
    ArrowDown,
    ArrowUp,
    Attachment,
    Braces,
    Branch,
    Chat,
    Check,
    ChevronDown,
    ChevronRight,
    Clear,
    Close,
    Code,
    Commit,
    Console,
    Copy,
    Decrease,
    Delete,
    Device,
    Doc,
    Download,
    Edit,
    Export,
    External,
    Folder,
    FolderOpen,
    Goal,
    Hidden,
    Home,
    Image,
    Import,
    Increase,
    Info,
    Keyboard,
    Layers,
    Lead,
    Library,
    Loading,
    Lock,
    More,
    Narrow,
    Notifications,
    Permissions,
    Pin,
    Plugin,
    Prompt,
    Pull,
    PullRequest,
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
    Ship,
    Sidebar,
    Skill,
    Sliders,
    Star,
    Stepper,
    Stop,
    Sync,
    Tasks,
    Tool,
    Trash,
    Validate,
    Visible,
    Warning,
    Widen,
    Workshop,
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
            Self::Appearance => IconName::Palette,
            Self::Archive => IconName::Inbox,
            Self::ArrowDown => IconName::ArrowDown,
            Self::ArrowUp => IconName::ArrowUp,
            // Lucide's Paperclip isn't in the embedded subset.
            Self::Attachment => IconName::File,
            Self::Braces => IconName::Braces,
            Self::Branch => IconName::Network,
            Self::Chat => IconName::MessageSquare,
            Self::Check => IconName::Check,
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronRight => IconName::ChevronRight,
            Self::Clear => IconName::Eraser,
            Self::Close => IconName::Close,
            Self::Code => IconName::Code,
            Self::Commit => IconName::GitCommitHorizontal,
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Decrease => IconName::Minus,
            Self::Delete => IconName::Delete,
            Self::Device => IconName::User,
            Self::Doc => IconName::FileText,
            Self::Download => IconName::Download,
            Self::Edit => IconName::PenLine,
            Self::Export => IconName::Share,
            Self::External => IconName::ArrowUpRight,
            Self::Folder => IconName::Folder,
            Self::FolderOpen => IconName::FolderOpen,
            Self::Goal => IconName::Target,
            Self::Hidden => IconName::EyeOff,
            Self::Home => IconName::LayoutDashboard,
            Self::Image => IconName::Image,
            Self::Import => IconName::Import,
            Self::Increase => IconName::Plus,
            Self::Info => IconName::Info,
            Self::Keyboard => IconName::CaseSensitive,
            Self::Layers => IconName::Layers,
            Self::Lead => IconName::CircleUser,
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::Lock => IconName::Lock,
            Self::More => IconName::EllipsisVertical,
            Self::Narrow => IconName::FoldHorizontal,
            Self::Notifications => IconName::Bell,
            Self::Permissions => IconName::Shield,
            Self::Pin => IconName::Star,
            Self::Plugin => IconName::Puzzle,
            Self::Prompt => IconName::Zap,
            Self::Pull => IconName::ArrowDown,
            Self::PullRequest => IconName::GitPullRequest,
            Self::Question => IconName::CircleAlert,
            Self::Queued => IconName::Inbox,
            Self::Restore => IconName::Undo2,
            Self::Retry => IconName::RotateCw,
            Self::Review => IconName::Eye,
            Self::Rewind => IconName::Undo2,
            Self::Run => IconName::Play,
            Self::Search => IconName::Search,
            Self::Send => IconName::ArrowRight,
            Self::Server => IconName::Server,
            Self::Settings => IconName::Settings,
            Self::Ship => IconName::Rocket,
            Self::Sidebar => IconName::PanelLeft,
            Self::Skill => IconName::Sparkle,
            Self::Sliders => IconName::Settings2,
            Self::Star => IconName::Star,
            Self::Stepper => IconName::ChevronsUpDown,
            Self::Stop => IconName::Square,
            Self::Sync => IconName::RotateCw,
            Self::Tasks => IconName::ListChecks,
            Self::Tool => IconName::Wrench,
            Self::Trash => IconName::Trash,
            Self::Validate => IconName::CircleCheck,
            Self::Visible => IconName::Eye,
            Self::Warning => IconName::TriangleAlert,
            Self::Widen => IconName::UnfoldHorizontal,
            Self::Workshop => IconName::Hammer,
        }
    }

    /// The SVG the app's asset source serves for this key.
    pub fn path(self) -> SharedString {
        self.glyph().path()
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    Icon::new(key.glyph()).size(size.px())
}
