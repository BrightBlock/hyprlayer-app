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
        ArrowDownToLine,
        ArrowUpRight,
        Box,
        Braces,
        CircleCheck,
        Code,
        Columns2,
        Download,
        Eraser,
        File,
        FoldHorizontal,
        FolderOpen,
        Gauge,
        GitBranch,
        GitCommitHorizontal,
        GitFork,
        GitPullRequest,
        Globe,
        Hammer,
        Hash,
        House,
        Image,
        Import,
        Layers,
        Lightbulb,
        ListChecks,
        Lock,
        MessageSquare,
        MessageSquarePlus,
        MessagesSquare,
        PanelRight,
        PenLine,
        Pin,
        Puzzle,
        Rocket,
        Rows2,
        Server,
        Share,
        Shield,
        Sparkle,
        Target,
        Terminal,
        Trash,
        UnfoldHorizontal,
        Wrench,
        Zap,
    ]
);

/// `Icon.tsx`'s Home glyph; Lambda isn't in gpui-kit-assets' catalog.
const LAMBDA_PATH: &str = "icons/lambda.svg";
const LAMBDA: &[u8] = include_bytes!("../assets/icons/lambda.svg");

/// The asset source the app runs with: gpui-component's bundle, then `Extra`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == LAMBDA_PATH {
            return Ok(Some(Cow::Borrowed(LAMBDA)));
        }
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
    ChevronLeft,
    ChevronRight,
    Clear,
    Close,
    Code,
    Comment,
    Commit,
    Console,
    Copy,
    Decrease,
    Delete,
    Device,
    /// Icon.tsx's `docText`.
    Doc,
    Download,
    Edit,
    Export,
    External,
    /// Icon.tsx's `doc`.
    File,
    Folder,
    FolderOpen,
    Goal,
    Hash,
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
    QuotaLow,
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
    Tip,
    Tool,
    Trash,
    Validate,
    Visible,
    Warning,
    Widen,
    Workshop,
    Projects,
    Panels,
    Globe,
    Split,
    MainCheckout,
    Worktree,
    Sessions,
    Terminal,
    SplitDown,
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
    fn glyph(self) -> Option<IconName> {
        Some(match self {
            Self::Add => IconName::Plus,
            Self::Agents => IconName::Bot,
            Self::Appearance => IconName::Palette,
            Self::Archive => IconName::Inbox,
            Self::ArrowDown => IconName::ArrowDown,
            Self::ArrowUp => IconName::ArrowUp,
            // Lucide's Paperclip isn't in the embedded subset.
            Self::Attachment => IconName::File,
            Self::Braces => IconName::Braces,
            Self::Branch => IconName::GitBranch,
            Self::Chat => IconName::MessageSquare,
            Self::Check => IconName::Check,
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronLeft => IconName::ChevronLeft,
            Self::ChevronRight => IconName::ChevronRight,
            Self::Clear => IconName::Eraser,
            Self::Close => IconName::Close,
            Self::Code => IconName::Code,
            Self::Comment => IconName::MessageSquarePlus,
            Self::Commit => IconName::GitCommitHorizontal,
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Decrease => IconName::Minus,
            Self::Delete => IconName::Delete,
            Self::Device => IconName::User,
            Self::Doc => IconName::File,
            Self::Download => IconName::Download,
            Self::Edit => IconName::PenLine,
            Self::Export => IconName::Share,
            Self::External => IconName::ArrowUpRight,
            Self::File => IconName::File,
            Self::Folder => IconName::Folder,
            Self::FolderOpen => IconName::FolderOpen,
            Self::Goal => IconName::Target,
            Self::Hash => IconName::Hash,
            Self::Hidden => IconName::EyeOff,
            Self::Home => return None,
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
            Self::Pin => IconName::Pin,
            Self::Plugin => IconName::Puzzle,
            Self::Prompt => IconName::Zap,
            Self::Pull => IconName::ArrowDownToLine,
            Self::PullRequest => IconName::GitPullRequest,
            Self::Question => IconName::CircleAlert,
            Self::QuotaLow => IconName::Gauge,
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
            Self::Tip => IconName::Lightbulb,
            Self::Tool => IconName::Wrench,
            Self::Trash => IconName::Trash,
            Self::Validate => IconName::CircleCheck,
            Self::Visible => IconName::Eye,
            Self::Warning => IconName::TriangleAlert,
            Self::Widen => IconName::UnfoldHorizontal,
            Self::Workshop => IconName::Hammer,
            Self::Projects => IconName::Box,
            Self::Panels => IconName::PanelRight,
            Self::Globe => IconName::Globe,
            Self::Split => IconName::Columns2,
            Self::MainCheckout => IconName::House,
            Self::Worktree => IconName::GitFork,
            Self::Sessions => IconName::MessagesSquare,
            Self::Terminal => IconName::Terminal,
            Self::SplitDown => IconName::Rows2,
        })
    }

    /// The SVG the app's asset source serves for this key.
    pub fn path(self) -> SharedString {
        self.glyph()
            .map_or_else(|| LAMBDA_PATH.into(), |glyph| glyph.path())
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    key.glyph()
        .map_or_else(|| Icon::default().path(LAMBDA_PATH), Icon::new)
        .size(size.px())
}
