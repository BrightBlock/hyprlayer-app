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
        Download,
        FolderOpen,
        FoldHorizontal,
        GitCommitHorizontal,
        GitPullRequest,
        Import,
        Layers,
        Puzzle,
        Rocket,
        Share,
        Shield,
        Sparkle,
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
        let mut paths = gpui_kit_assets::Assets.list(path)?;
        paths.extend(Extra.list(path)?);
        Ok(paths)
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
    Layers,
    Plugin,
    Skill,
    Prompt,
    Import,
    Export,
    PullRequest,
    Permissions,
    External,
    Braces,
    Commit,
    Download,
    Ship,
    Tool,
    FolderOpen,
    Sync,
    Widen,
    Narrow,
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
            Self::Branch => IconName::Network,
            Self::Check => IconName::Check,
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronRight => IconName::ChevronRight,
            Self::Close => IconName::Close,
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Delete => IconName::Delete,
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
            Self::More => IconName::EllipsisVertical,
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
            Self::Layers => IconName::Layers,
            Self::Plugin => IconName::Puzzle,
            Self::Skill => IconName::Sparkle,
            Self::Prompt => IconName::Zap,
            Self::Import => IconName::Import,
            Self::Export => IconName::Share,
            Self::PullRequest => IconName::GitPullRequest,
            Self::Permissions => IconName::Shield,
            Self::External => IconName::ArrowUpRight,
            Self::Braces => IconName::Braces,
            Self::Commit => IconName::GitCommitHorizontal,
            Self::Download => IconName::Download,
            Self::Ship => IconName::Rocket,
            Self::Tool => IconName::Wrench,
            Self::FolderOpen => IconName::FolderOpen,
            Self::Sync => IconName::RotateCw,
            Self::Widen => IconName::UnfoldHorizontal,
            Self::Narrow => IconName::FoldHorizontal,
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
