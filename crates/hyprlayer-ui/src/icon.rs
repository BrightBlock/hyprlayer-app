//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! Only gpui-component's bundled Lucide subset is embedded; other Lucide glyphs are vendored in
//! `assets/icons`.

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
    Chat,
    Check,
    ChevronDown,
    ChevronRight,
    Clear,
    Close,
    Code,
    Console,
    Copy,
    Delete,
    Device,
    Doc,
    Edit,
    Folder,
    Goal,
    Home,
    Image,
    Info,
    Lead,
    LeadLocal,
    LeadRemote,
    Library,
    Loading,
    Lock,
    More,
    Permissions,
    Pin,
    Prompt,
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
    Star,
    Stop,
    Tasks,
    Validate,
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
    Projects,
    Panels,
    Globe,
    Split,
    MainCheckout,
    Worktree,
    Sessions,
    Terminal,
    SplitDown,
    PanelBottom,
    Tool,
    ChevronLeft,
    Skill,
    Usage,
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

/// Lucide glyphs the embedded subset lacks.
const TRASH: &[u8] = include_bytes!("../assets/icons/trash.svg");
const LOCK: &[u8] = include_bytes!("../assets/icons/lock.svg");
const TARGET: &[u8] = include_bytes!("../assets/icons/target.svg");
const MESSAGE_SQUARE: &[u8] = include_bytes!("../assets/icons/message-square.svg");
const LIST_CHECKS: &[u8] = include_bytes!("../assets/icons/list-checks.svg");
const CODE: &[u8] = include_bytes!("../assets/icons/code.svg");
const CIRCLE_CHECK: &[u8] = include_bytes!("../assets/icons/circle-check.svg");
const IMAGE: &[u8] = include_bytes!("../assets/icons/image.svg");
const ERASER: &[u8] = include_bytes!("../assets/icons/eraser.svg");
// Tauri fills its stop square (`FILLED` in Icon.tsx).
const SQUARE_FILLED: &[u8] = include_bytes!("../assets/icons/square-filled.svg");
const LAMBDA: &[u8] = include_bytes!("../assets/icons/lambda.svg");
const BOX: &[u8] = include_bytes!("../assets/icons/box.svg");
const PANEL_RIGHT: &[u8] = include_bytes!("../assets/icons/panel-right.svg");
const GLOBE: &[u8] = include_bytes!("../assets/icons/globe.svg");
const COLUMNS_2: &[u8] = include_bytes!("../assets/icons/columns-2.svg");
const GIT_BRANCH: &[u8] = include_bytes!("../assets/icons/git-branch.svg");
const HOUSE: &[u8] = include_bytes!("../assets/icons/house.svg");
const GIT_FORK: &[u8] = include_bytes!("../assets/icons/git-fork.svg");
const MESSAGES_SQUARE: &[u8] = include_bytes!("../assets/icons/messages-square.svg");
const FILE: &[u8] = include_bytes!("../assets/icons/file.svg");
const SERVER: &[u8] = include_bytes!("../assets/icons/server.svg");
const PIN: &[u8] = include_bytes!("../assets/icons/pin.svg");
const TERMINAL: &[u8] = include_bytes!("../assets/icons/terminal.svg");
const ROWS_2: &[u8] = include_bytes!("../assets/icons/rows-2.svg");
const ZAP: &[u8] = include_bytes!("../assets/icons/zap.svg");
const PEN_LINE: &[u8] = include_bytes!("../assets/icons/pen-line.svg");
const PANEL_BOTTOM: &[u8] = include_bytes!("../assets/icons/panel-bottom.svg");
const WRENCH: &[u8] = include_bytes!("../assets/icons/wrench.svg");
const ARROW_UP_RIGHT: &[u8] = include_bytes!("../assets/icons/arrow-up-right.svg");
const LAPTOP: &[u8] = include_bytes!("../assets/icons/laptop.svg");
const SMARTPHONE: &[u8] = include_bytes!("../assets/icons/smartphone.svg");
const SPARKLE: &[u8] = include_bytes!("../assets/icons/sparkle.svg");
const CHART: &[u8] = include_bytes!("../assets/icons/chart-no-axes-column-increasing.svg");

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
            Self::Branch => return Icon::default().data(GIT_BRANCH),
            Self::Chat => return Icon::default().data(MESSAGE_SQUARE),
            Self::Check => IconName::Check,
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronRight => IconName::ChevronRight,
            Self::Clear => return Icon::default().data(ERASER),
            Self::Close => IconName::Close,
            Self::Code => return Icon::default().data(CODE),
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Delete => IconName::Delete,
            Self::Device => return Icon::default().data(LAPTOP),
            Self::Doc => return Icon::default().data(FILE),
            Self::Edit => return Icon::default().data(PEN_LINE),
            Self::Folder => IconName::Folder,
            Self::Goal => return Icon::default().data(TARGET),
            Self::Home => return Icon::default().data(LAMBDA),
            Self::Image => return Icon::default().data(IMAGE),
            Self::Info => IconName::Info,
            Self::Lead => return Icon::default().data(LAMBDA),
            Self::LeadLocal => return Icon::default().data(LAPTOP),
            Self::LeadRemote => return Icon::default().data(SMARTPHONE),
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::Lock => return Icon::default().data(LOCK),
            Self::Trash => return Icon::default().data(TRASH),
            Self::More => IconName::EllipsisVertical,
            Self::Permissions => IconName::CircleAlert,
            Self::Pin => return Icon::default().data(PIN),
            Self::Prompt => return Icon::default().data(ZAP),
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
            Self::Server => return Icon::default().data(SERVER),
            Self::Settings => IconName::Settings,
            Self::Sidebar => IconName::PanelLeft,
            Self::Star => IconName::Star,
            Self::Stop => return Icon::default().data(SQUARE_FILLED),
            Self::Tasks => return Icon::default().data(LIST_CHECKS),
            Self::Validate => return Icon::default().data(CIRCLE_CHECK),
            Self::Warning => IconName::TriangleAlert,
            Self::Appearance => IconName::Palette,
            Self::Decrease => IconName::Minus,
            Self::External => return Icon::default().data(ARROW_UP_RIGHT),
            Self::Increase => IconName::Plus,
            Self::Keyboard => IconName::CaseSensitive,
            Self::Notifications => IconName::Bell,
            Self::Plugin => IconName::Cpu,
            Self::Sliders => IconName::Settings2,
            Self::Hidden => IconName::EyeOff,
            Self::Visible => IconName::Eye,
            Self::Stepper => IconName::ChevronsUpDown,
            Self::Projects => return Icon::default().data(BOX),
            Self::Panels => return Icon::default().data(PANEL_RIGHT),
            Self::Globe => return Icon::default().data(GLOBE),
            Self::Split => return Icon::default().data(COLUMNS_2),
            Self::MainCheckout => return Icon::default().data(HOUSE),
            Self::Worktree => return Icon::default().data(GIT_FORK),
            Self::Sessions => return Icon::default().data(MESSAGES_SQUARE),
            Self::Terminal => return Icon::default().data(TERMINAL),
            Self::SplitDown => return Icon::default().data(ROWS_2),
            Self::PanelBottom => return Icon::default().data(PANEL_BOTTOM),
            Self::Tool => return Icon::default().data(WRENCH),
            Self::ChevronLeft => IconName::ChevronLeft,
            Self::Skill => return Icon::default().data(SPARKLE),
            Self::Usage => return Icon::default().data(CHART),
        };
        Icon::new(name)
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    key.glyph().size(size.px())
}
