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
    ChevronLeft,
    ChevronRight,
    Comment,
    Clear,
    Close,
    Code,
    Commit,
    Console,
    Copy,
    Delete,
    Device,
    /// Icon.tsx's `docText`.
    Doc,
    /// Icon.tsx's `doc`.
    File,
    Edit,
    Folder,
    Goal,
    Home,
    Image,
    Info,
    Lead,
    Library,
    Loading,
    Lock,
    More,
    Permissions,
    Pin,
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
    Sync,
    Tip,
    Hash,
    Braces,
    QuotaLow,
    Projects,
    Panels,
    Globe,
    Split,
    MainCheckout,
    Worktree,
    Sessions,
    Terminal,
    SplitDown,
    Inbox,
    Unread,
    Draft,
    Research,
    Handoff,
    Note,
    /// Icon.tsx's `docText`.
    DocText,
    Filter,
    Sort,
    LinkDoc,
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
const MESSAGE_SQUARE_PLUS: &[u8] = include_bytes!("../assets/icons/message-square-plus.svg");
const ROCKET: &[u8] = include_bytes!("../assets/icons/rocket.svg");
const GIT_PULL_REQUEST: &[u8] = include_bytes!("../assets/icons/git-pull-request.svg");
const GIT_COMMIT_HORIZONTAL: &[u8] = include_bytes!("../assets/icons/git-commit-horizontal.svg");
const GIT_BRANCH: &[u8] = include_bytes!("../assets/icons/git-branch.svg");
const LIGHTBULB: &[u8] = include_bytes!("../assets/icons/lightbulb.svg");
const HASH: &[u8] = include_bytes!("../assets/icons/hash.svg");
const BRACES: &[u8] = include_bytes!("../assets/icons/braces.svg");
const GAUGE: &[u8] = include_bytes!("../assets/icons/gauge.svg");
const ARROW_DOWN_TO_LINE: &[u8] = include_bytes!("../assets/icons/arrow-down-to-line.svg");
const ARROW_UP_RIGHT: &[u8] = include_bytes!("../assets/icons/arrow-up-right.svg");
const LAMBDA: &[u8] = include_bytes!("../assets/icons/lambda.svg");
const BOX: &[u8] = include_bytes!("../assets/icons/box.svg");
const PANEL_RIGHT: &[u8] = include_bytes!("../assets/icons/panel-right.svg");
const GLOBE: &[u8] = include_bytes!("../assets/icons/globe.svg");
const COLUMNS_2: &[u8] = include_bytes!("../assets/icons/columns-2.svg");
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
const ARCHIVE: &[u8] = include_bytes!("../assets/icons/archive.svg");
const CIRCLE_DOT: &[u8] = include_bytes!("../assets/icons/circle-dot.svg");
const PENCIL: &[u8] = include_bytes!("../assets/icons/pencil.svg");
const FLASK_CONICAL: &[u8] = include_bytes!("../assets/icons/flask-conical.svg");
const FORWARD: &[u8] = include_bytes!("../assets/icons/forward.svg");
const STICKY_NOTE: &[u8] = include_bytes!("../assets/icons/sticky-note.svg");
const LIST_FILTER: &[u8] = include_bytes!("../assets/icons/list-filter.svg");
const ARROW_DOWN_WIDE_NARROW: &[u8] = include_bytes!("../assets/icons/arrow-down-wide-narrow.svg");
const LINK_2: &[u8] = include_bytes!("../assets/icons/link-2.svg");
const INBOX: &[u8] = include_bytes!("../assets/icons/inbox.svg");
const FILE_TEXT: &[u8] = include_bytes!("../assets/icons/file-text.svg");

impl Key {
    fn glyph(self) -> Icon {
        let name = match self {
            Self::Add => IconName::Plus,
            Self::Agents => IconName::Bot,
            Self::Archive => return Icon::default().data(ARCHIVE),
            Self::ArrowDown => IconName::ArrowDown,
            Self::ArrowUp => IconName::ArrowUp,
            // Lucide's Paperclip isn't in the embedded subset.
            Self::Attachment => IconName::File,
            Self::Branch => return Icon::default().data(GIT_BRANCH),
            Self::Chat => return Icon::default().data(MESSAGE_SQUARE),
            Self::Check => IconName::Check,
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronLeft => IconName::ChevronLeft,
            Self::Comment => return Icon::default().data(MESSAGE_SQUARE_PLUS),
            Self::ChevronRight => IconName::ChevronRight,
            Self::Clear => return Icon::default().data(ERASER),
            Self::Close => IconName::Close,
            Self::Code => return Icon::default().data(CODE),
            Self::Commit => return Icon::default().data(GIT_COMMIT_HORIZONTAL),
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Delete => IconName::Delete,
            Self::Device => IconName::User,
            Self::Doc => return Icon::default().data(FILE),
            Self::File => return Icon::default().data(FILE),
            Self::Edit => return Icon::default().data(PEN_LINE),
            Self::Folder => IconName::Folder,
            Self::Goal => return Icon::default().data(TARGET),
            Self::Home => return Icon::default().data(LAMBDA),
            Self::Image => return Icon::default().data(IMAGE),
            Self::Info => IconName::Info,
            Self::Lead => IconName::CircleUser,
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::Lock => return Icon::default().data(LOCK),
            Self::Trash => return Icon::default().data(TRASH),
            Self::More => IconName::EllipsisVertical,
            Self::Permissions => IconName::CircleAlert,
            Self::Pin => return Icon::default().data(PIN),
            Self::Prompt => return Icon::default().data(ZAP),
            Self::Pull => return Icon::default().data(ARROW_DOWN_TO_LINE),
            Self::PullRequest => return Icon::default().data(GIT_PULL_REQUEST),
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
            Self::Ship => return Icon::default().data(ROCKET),
            Self::Sidebar => IconName::PanelLeft,
            Self::Star => IconName::Star,
            Self::Stop => IconName::Square,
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
            Self::Sync => IconName::RotateCw,
            Self::Tip => return Icon::default().data(LIGHTBULB),
            Self::Hash => return Icon::default().data(HASH),
            Self::Braces => return Icon::default().data(BRACES),
            Self::QuotaLow => return Icon::default().data(GAUGE),
            Self::Projects => return Icon::default().data(BOX),
            Self::Panels => return Icon::default().data(PANEL_RIGHT),
            Self::Globe => return Icon::default().data(GLOBE),
            Self::Split => return Icon::default().data(COLUMNS_2),
            Self::MainCheckout => return Icon::default().data(HOUSE),
            Self::Worktree => return Icon::default().data(GIT_FORK),
            Self::Sessions => return Icon::default().data(MESSAGES_SQUARE),
            Self::Terminal => return Icon::default().data(TERMINAL),
            Self::SplitDown => return Icon::default().data(ROWS_2),
            Self::Inbox => return Icon::default().data(INBOX),
            Self::Unread => return Icon::default().data(CIRCLE_DOT),
            Self::Draft => return Icon::default().data(PENCIL),
            Self::Research => return Icon::default().data(FLASK_CONICAL),
            Self::Handoff => return Icon::default().data(FORWARD),
            Self::Note => return Icon::default().data(STICKY_NOTE),
            Self::DocText => return Icon::default().data(FILE_TEXT),
            Self::Filter => return Icon::default().data(LIST_FILTER),
            Self::Sort => return Icon::default().data(ARROW_DOWN_WIDE_NARROW),
            Self::LinkDoc => return Icon::default().data(LINK_2),
        };
        Icon::new(name)
    }
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Icon {
    key.glyph().size(size.px())
}
