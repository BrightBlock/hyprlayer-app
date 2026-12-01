//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! Only gpui-component's bundled Lucide subset is embedded; other Lucide glyphs are vendored in
//! `assets/icons`.

use crate::scale::zpx;
use std::time::Duration;

use gpui::{
    bounce, div, ease_in_out, percentage, Animation, AnimationExt as _, Hsla, IntoElement,
    ParentElement as _, Rems, Styled, Transformation,
};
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
    Repeat,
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
    Skill,
    Star,
    Stop,
    Tasks,
    Terminal,
    Tool,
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
/// `Icon.tsx`'s `FILLED`: stop is a solid square.
const SQUARE_FILLED: &[u8] = include_bytes!("../assets/icons/square-filled.svg");
const WRENCH: &[u8] = include_bytes!("../assets/icons/wrench.svg");
const ZAP: &[u8] = include_bytes!("../assets/icons/zap.svg");
const SPARKLE: &[u8] = include_bytes!("../assets/icons/sparkle.svg");
const SHIELD: &[u8] = include_bytes!("../assets/icons/shield.svg");
const CIRCLE_HELP: &[u8] = include_bytes!("../assets/icons/circle-help.svg");
const REPEAT: &[u8] = include_bytes!("../assets/icons/repeat.svg");
const LAPTOP: &[u8] = include_bytes!("../assets/icons/laptop.svg");
const TEXT: &[u8] = include_bytes!("../assets/icons/text.svg");
const PEN_LINE: &[u8] = include_bytes!("../assets/icons/pen-line.svg");
const FILE: &[u8] = include_bytes!("../assets/icons/file.svg");
const TERMINAL: &[u8] = include_bytes!("../assets/icons/terminal.svg");
const SERVER: &[u8] = include_bytes!("../assets/icons/server.svg");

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
            Self::Home => IconName::LayoutDashboard,
            Self::Image => return Icon::default().data(IMAGE),
            Self::Info => IconName::Info,
            Self::Lead => IconName::CircleUser,
            Self::Library => IconName::BookOpen,
            Self::Loading => IconName::LoaderCircle,
            Self::Lock => return Icon::default().data(LOCK),
            Self::Trash => return Icon::default().data(TRASH),
            Self::More => IconName::EllipsisVertical,
            Self::Permissions => return Icon::default().data(SHIELD),
            Self::Pin => IconName::Star,
            Self::Prompt => return Icon::default().data(ZAP),
            Self::Pull => IconName::ArrowDown,
            Self::Question => return Icon::default().data(CIRCLE_HELP),
            Self::Queued => return Icon::default().data(TEXT),
            Self::Repeat => return Icon::default().data(REPEAT),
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
            Self::Skill => return Icon::default().data(SPARKLE),
            Self::Star => IconName::Star,
            Self::Stop => return Icon::default().data(SQUARE_FILLED),
            Self::Tasks => return Icon::default().data(LIST_CHECKS),
            Self::Terminal => return Icon::default().data(TERMINAL),
            Self::Tool => return Icon::default().data(WRENCH),
            Self::Validate => return Icon::default().data(CIRCLE_CHECK),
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

/// `<Spinner>`: the loading glyph turning once a second (`animate-spin`).
pub fn spinner(size: Size) -> impl IntoElement {
    icon(Key::Loading, size).with_animation(
        "spin",
        Animation::new(Duration::from_secs(1)).repeat(),
        |el, delta| el.transform(Transformation::rotate(percentage(delta))),
    )
}

/// `animate-work-pulse`: the glyph swells and brightens every 1.5s inside a `currentColor` glow.
pub fn work_pulse(key: Key, size: Size, color: Hsla) -> impl IntoElement {
    let glyph = move |phase: f32| {
        let swell = bounce(ease_in_out)(phase);
        let scale = 0.95 + 0.1 * swell;
        div()
            .flex_shrink_0()
            .size(size.px())
            .opacity(0.85 + 0.15 * swell)
            // `box-shadow` on the SVG paints nothing in WebKit; a GPUI shadow would show a box.
            .child(
                icon(key, size)
                    .text_color(color)
                    .transform(Transformation::scale(gpui::size(scale, scale))),
            )
    };
    glyph(0.).with_animation(
        "work-pulse",
        Animation::new(Duration::from_millis(1500)).repeat(),
        move |_, phase| glyph(phase),
    )
}
