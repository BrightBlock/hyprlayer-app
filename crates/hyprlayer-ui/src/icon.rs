//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! The app embeds gpui-component's bundled Lucide subset plus `Extra`'s glyphs, so a key outside
//! the subset adds its glyph to `Extra`.

use std::borrow::Cow;

use gpui::{px, AssetSource, Pixels, SharedString, Styled};
use gpui_component::Icon;
use gpui_kit_assets::IconName;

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
        Image,
        Import,
        Layers,
        ListChecks,
        Lock,
        MessageSquare,
        Puzzle,
        Rocket,
        Share,
        Shield,
        Sparkle,
        Target,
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
    Home,
    Image,
    Import,
    Info,
    Layers,
    Lead,
    Library,
    Loading,
    Lock,
    More,
    Narrow,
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
    Stop,
    Sync,
    Tasks,
    Tool,
    Validate,
    Warning,
    Widen,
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
    fn glyph(self) -> IconName {
        match self {
            Self::Add => IconName::Plus,
            Self::Agents => IconName::Bot,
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
            Self::Delete => IconName::Delete,
            Self::Device => IconName::User,
            Self::Doc => IconName::FileText,
            Self::Download => IconName::Download,
            // The bundled subset has no pen; `edit` opens a check's settings.
            Self::Edit => IconName::Settings2,
            Self::Export => IconName::Share,
            Self::External => IconName::ArrowUpRight,
            Self::Folder => IconName::Folder,
            Self::FolderOpen => IconName::FolderOpen,
            Self::Goal => IconName::Target,
            Self::Home => IconName::LayoutDashboard,
            Self::Image => IconName::Image,
            Self::Import => IconName::Import,
            Self::Info => IconName::Info,
            Self::Layers => IconName::Layers,
            Self::Lead => IconName::CircleUser,
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::Lock => IconName::Lock,
            Self::More => IconName::EllipsisVertical,
            Self::Narrow => IconName::FoldHorizontal,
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
            Self::Server => IconName::HardDrive,
            Self::Settings => IconName::Settings,
            Self::Ship => IconName::Rocket,
            Self::Sidebar => IconName::PanelLeft,
            Self::Skill => IconName::Sparkle,
            Self::Stop => IconName::Square,
            Self::Sync => IconName::RotateCw,
            Self::Tasks => IconName::ListChecks,
            Self::Tool => IconName::Wrench,
            Self::Validate => IconName::CircleCheck,
            Self::Warning => IconName::TriangleAlert,
            Self::Widen => IconName::UnfoldHorizontal,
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
