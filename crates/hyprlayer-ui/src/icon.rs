//! Semantic icon keys and size tiers (ADR-0006 "Icons"); keys and glyphs follow `Icon.tsx`.
//! Only gpui-component's bundled Lucide subset is embedded; other Lucide glyphs are vendored in
//! `assets/icons`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use crate::hint::hint;
use crate::scale::{device_pixels, zpx};
use gpui::{
    AbsoluteLength, AnyElement, App, AssetSource, DefiniteLength, Easing, Hsla, IntoElement,
    Length, Pixels, Radians, Rems, RenderOnce, SharedString, StyleRefinement, Styled, Svg,
    TimedTransformation, Transformation, Window, px, svg,
};
use gpui_component::{Icon, IconName, IconNamed as _};

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        gpui_kit_assets::Assets
            .load(path)
            .map(|maybe| maybe.map(|bytes| rewrite_stroke(bytes, "1.5")))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        gpui_kit_assets::Assets.list(path)
    }
}

fn rewrite_stroke(bytes: Cow<'static, [u8]>, width: &str) -> Cow<'static, [u8]> {
    match std::str::from_utf8(&bytes) {
        Ok(text) if text.contains("stroke-width=\"2\"") => Cow::Owned(
            text.replace("stroke-width=\"2\"", &format!("stroke-width=\"{width}\""))
                .into_bytes(),
        ),
        _ => bytes,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Add,
    Agents,
    Archive,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Attachment,
    Branch,
    Chat,
    Check,
    /// Icon.tsx's `checkSkipped`.
    CheckSkipped,
    /// Icon.tsx's `checkCancelled`.
    CheckCancelled,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    CirclePlus,
    Comment,
    Clear,
    Close,
    CloudUpload,
    Code,
    Commit,
    Console,
    Copy,
    Cpu,
    Delete,
    Device,
    /// Icon.tsx's `doc` (plain file outline; use `DocText` for `docText`).
    Doc,
    /// Alias of `Doc` (plain file outline).
    File,
    Edit,
    Folder,
    FolderOpen,
    Github,
    Goal,
    History,
    Home,
    Image,
    Info,
    Lead,
    LeadLocal,
    LeadRemote,
    Library,
    Load,
    Loading,
    Lock,
    Memory,
    More,
    Permissions,
    Pin,
    Prompt,
    Pull,
    PullRequest,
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
    Ship,
    Sidebar,
    Skill,
    Star,
    /// A pinned item's star, filled.
    Pinned,
    Stop,
    Swap,
    Tasks,
    Terminal,
    Tool,
    Validate,
    Trash,
    Usage,
    Warning,
    /// Icon.tsx's `failed`.
    Failed,
    /// Icon.tsx's `paused`.
    Paused,
    Appearance,
    Decrease,
    External,
    Increase,
    Keyboard,
    Notifications,
    Plugin,
    Sliders,
    Multiplexer,
    Hidden,
    Visible,
    Stepper,
    Workshop,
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
    SplitDown,
    PaneZoom,
    PaneRestore,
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
    PanelBottom,
    Download,
    Update,
    Export,
    Import,
    Layers,
    Narrow,
    Widen,
    /// Icon.tsx's `wake`.
    Wake,
    /// The board's view switch: the triage inbox, the stage columns, the table.
    ViewTriage,
    ViewBoard,
    ViewTable,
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

    fn stroke_width(self) -> &'static str {
        match self {
            Self::Xs => "1.8",
            Self::Sm | Self::Md | Self::Rail | Self::Lg => "1.5",
        }
    }
}

/// SVG bytes for `key` at `size`, with stroke width matching `Icon.tsx` (`1.8` at `xs`, `1.5` above).
/// Memoised because icons rebuild every frame; the set is bounded by keys × two widths.
pub fn svg_data(key: Key, size: Size) -> &'static [u8] {
    svg_data_with_stroke(key, size.stroke_width())
}

fn svg_data_with_stroke(key: Key, width: &'static str) -> &'static [u8] {
    type Glyphs = HashMap<(Key, &'static str), &'static [u8]>;
    thread_local! {
        static LOCAL: RefCell<Glyphs> = RefCell::new(HashMap::new());
    }
    if let Some(bytes) = LOCAL.with(|c| c.borrow().get(&(key, width)).copied()) {
        return bytes;
    }
    static SHARED: LazyLock<Mutex<Glyphs>> = LazyLock::new(Default::default);
    let bytes = {
        let mut cache = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        *cache.entry((key, width)).or_insert_with(|| {
            let raw = match key.source() {
                Source::Name(name) => gpui_kit_assets::Assets
                    .load(&name.path())
                    .ok()
                    .flatten()
                    .unwrap_or(Cow::Borrowed(&[])),
                Source::Data(data) => Cow::Borrowed(data),
            };
            Box::leak(rewrite_stroke(raw, width).into_owned().into_boxed_slice())
        })
    };
    LOCAL.with(|c| c.borrow_mut().insert((key, width), bytes));
    bytes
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
const CLOUD_UPLOAD: &[u8] = include_bytes!("../assets/icons/cloud-upload.svg");
const ARCHIVE: &[u8] = include_bytes!("../assets/icons/archive.svg");
const SERVER: &[u8] = include_bytes!("../assets/icons/server.svg");
const HAMMER: &[u8] = include_bytes!("../assets/icons/hammer.svg");
const KEYBOARD: &[u8] = include_bytes!("../assets/icons/keyboard.svg");
/// `Icon.tsx`'s `FILLED`: stop is a solid square.
const SQUARE_FILLED: &[u8] = include_bytes!("../assets/icons/square-filled.svg");
const STAR_FILLED: &[u8] = include_bytes!("../assets/icons/star-filled.svg");
const CIRCLE_FILLED: &[u8] = include_bytes!("../assets/icons/circle-filled.svg");
const WRENCH: &[u8] = include_bytes!("../assets/icons/wrench.svg");
const LAYOUT_GRID: &[u8] = include_bytes!("../assets/icons/layout-grid.svg");
const SLIDERS_HORIZONTAL: &[u8] = include_bytes!("../assets/icons/sliders-horizontal.svg");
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
const HISTORY: &[u8] = include_bytes!("../assets/icons/history.svg");
const CLOCK: &[u8] = include_bytes!("../assets/icons/clock.svg");
const CIRCLE_PLUS: &[u8] = include_bytes!("../assets/icons/circle-plus.svg");
const BOX: &[u8] = include_bytes!("../assets/icons/box.svg");
const PANEL_RIGHT: &[u8] = include_bytes!("../assets/icons/panel-right.svg");
const GLOBE: &[u8] = include_bytes!("../assets/icons/globe.svg");
const COLUMNS_2: &[u8] = include_bytes!("../assets/icons/columns-2.svg");
const HOUSE: &[u8] = include_bytes!("../assets/icons/house.svg");
const GIT_FORK: &[u8] = include_bytes!("../assets/icons/git-fork.svg");
const MESSAGES_SQUARE: &[u8] = include_bytes!("../assets/icons/messages-square.svg");
const FILE: &[u8] = include_bytes!("../assets/icons/file.svg");
const PIN: &[u8] = include_bytes!("../assets/icons/pin.svg");
const TERMINAL: &[u8] = include_bytes!("../assets/icons/terminal.svg");
const ROWS_2: &[u8] = include_bytes!("../assets/icons/rows-2.svg");
const MAXIMIZE_2: &[u8] = include_bytes!("../assets/icons/maximize-2.svg");
const MINIMIZE_2: &[u8] = include_bytes!("../assets/icons/minimize-2.svg");
const ZAP: &[u8] = include_bytes!("../assets/icons/zap.svg");
const SPARKLE: &[u8] = include_bytes!("../assets/icons/sparkle.svg");
const SHIELD: &[u8] = include_bytes!("../assets/icons/shield.svg");
const CIRCLE_HELP: &[u8] = include_bytes!("../assets/icons/circle-help.svg");
const REPEAT: &[u8] = include_bytes!("../assets/icons/repeat.svg");
const LAPTOP: &[u8] = include_bytes!("../assets/icons/laptop.svg");
const SMARTPHONE: &[u8] = include_bytes!("../assets/icons/smartphone.svg");
const TEXT: &[u8] = include_bytes!("../assets/icons/text.svg");
const PEN_LINE: &[u8] = include_bytes!("../assets/icons/pen-line.svg");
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
const PANEL_BOTTOM: &[u8] = include_bytes!("../assets/icons/panel-bottom.svg");
const DOWNLOAD: &[u8] = include_bytes!("../assets/icons/download.svg");
const CIRCLE_ARROW_UP: &[u8] = include_bytes!("../assets/icons/circle-arrow-up.svg");
const CHART: &[u8] = include_bytes!("../assets/icons/chart-no-axes-column-increasing.svg");
const PUZZLE: &[u8] = include_bytes!("../assets/icons/puzzle.svg");
const SHARE: &[u8] = include_bytes!("../assets/icons/share.svg");
const IMPORT: &[u8] = include_bytes!("../assets/icons/import.svg");
const LAYERS: &[u8] = include_bytes!("../assets/icons/layers.svg");
const FOLD_HORIZONTAL: &[u8] = include_bytes!("../assets/icons/fold-horizontal.svg");
const UNFOLD_HORIZONTAL: &[u8] = include_bytes!("../assets/icons/unfold-horizontal.svg");
const ALARM_CLOCK: &[u8] = include_bytes!("../assets/icons/alarm-clock.svg");
const BAN: &[u8] = include_bytes!("../assets/icons/ban.svg");
const WAYPOINTS: &[u8] = include_bytes!("../assets/icons/waypoints.svg");
const SQUARE_KANBAN: &[u8] = include_bytes!("../assets/icons/square-kanban.svg");
const TABLE_2: &[u8] = include_bytes!("../assets/icons/table-2.svg");
const CPU: &[u8] = include_bytes!("../assets/icons/cpu.svg");
const MEMORY_STICK: &[u8] = include_bytes!("../assets/icons/memory-stick.svg");
const ARROW_DOWN_UP: &[u8] = include_bytes!("../assets/icons/arrow-down-up.svg");

impl Key {
    fn source(self) -> Source {
        let name = match self {
            Self::Add => IconName::Plus,
            Self::Agents => IconName::Bot,
            Self::Archive => return Source::Data(ARCHIVE),
            Self::ArrowDown => IconName::ArrowDown,
            Self::ArrowLeft => IconName::ArrowLeft,
            Self::ArrowRight => IconName::ArrowRight,
            Self::ArrowUp => IconName::ArrowUp,
            // Lucide's Paperclip isn't in the embedded subset.
            Self::Attachment => IconName::File,
            Self::Branch => return Source::Data(GIT_BRANCH),
            Self::Chat => return Source::Data(MESSAGE_SQUARE),
            Self::Library => return Source::Data(WAYPOINTS),
            Self::Check => IconName::Check,
            Self::CheckSkipped => IconName::Minus,
            Self::CheckCancelled => return Source::Data(BAN),
            Self::ChevronDown => IconName::ChevronDown,
            Self::ChevronLeft => IconName::ChevronLeft,
            Self::Comment => return Source::Data(MESSAGE_SQUARE_PLUS),
            Self::ChevronRight => IconName::ChevronRight,
            Self::ChevronUp => IconName::ChevronUp,
            Self::CirclePlus => return Source::Data(CIRCLE_PLUS),
            Self::Clear => return Source::Data(ERASER),
            Self::Close => IconName::Close,
            Self::CloudUpload => return Source::Data(CLOUD_UPLOAD),
            Self::Code => return Source::Data(CODE),
            Self::Commit => return Source::Data(GIT_COMMIT_HORIZONTAL),
            Self::Console => IconName::SquareTerminal,
            Self::Copy => IconName::Copy,
            Self::Cpu => return Source::Data(CPU),
            Self::Delete => IconName::Delete,
            Self::Device => return Source::Data(LAPTOP),
            Self::Doc => return Source::Data(FILE),
            Self::File => return Source::Data(FILE),
            Self::Edit => return Source::Data(PEN_LINE),
            Self::Folder => IconName::Folder,
            Self::FolderOpen => IconName::FolderOpen,
            Self::Github => IconName::Github,
            Self::Goal => return Source::Data(TARGET),
            Self::History => return Source::Data(HISTORY),
            Self::Home => return Source::Data(LAMBDA),
            Self::Image => return Source::Data(IMAGE),
            Self::Info => IconName::Info,
            Self::Lead => return Source::Data(LAMBDA),
            Self::LeadLocal => return Source::Data(LAPTOP),
            Self::LeadRemote => return Source::Data(SMARTPHONE),
            Self::Loading => IconName::LoaderCircle,
            Self::Load => return Source::Data(GAUGE),
            Self::Lock => return Source::Data(LOCK),
            Self::Memory => return Source::Data(MEMORY_STICK),
            Self::Trash => return Source::Data(TRASH),
            Self::More => IconName::EllipsisVertical,
            Self::Permissions => return Source::Data(SHIELD),
            Self::Pin => return Source::Data(PIN),
            Self::Prompt => return Source::Data(ZAP),
            Self::Pull => return Source::Data(ARROW_DOWN_TO_LINE),
            Self::PullRequest => return Source::Data(GIT_PULL_REQUEST),
            Self::Question => return Source::Data(CIRCLE_HELP),
            Self::Queued => return Source::Data(TEXT),
            Self::Repeat => return Source::Data(REPEAT),
            Self::Restore => IconName::Undo2,
            Self::Retry => IconName::RotateCw,
            Self::Review => IconName::Eye,
            Self::Rewind => IconName::Undo2,
            Self::Run => IconName::Play,
            Self::Search => IconName::Search,
            Self::Send => IconName::ArrowRight,
            Self::Server => return Source::Data(SERVER),
            Self::Settings => IconName::Settings,
            Self::Ship => return Source::Data(ROCKET),
            Self::Sidebar => IconName::PanelLeft,
            Self::Skill => return Source::Data(SPARKLE),
            Self::Star => IconName::Star,
            Self::Pinned => return Source::Data(STAR_FILLED),
            Self::Stop => return Source::Data(SQUARE_FILLED),
            Self::Swap => return Source::Data(ARROW_DOWN_UP),
            Self::Tasks => return Source::Data(LIST_CHECKS),
            Self::Terminal => return Source::Data(TERMINAL),
            Self::Tool => return Source::Data(WRENCH),
            Self::Validate => return Source::Data(CIRCLE_CHECK),
            Self::Usage => return Source::Data(CHART),
            Self::Warning | Self::Failed => IconName::TriangleAlert,
            Self::Paused => return Source::Data(CLOCK),
            Self::Appearance => IconName::Palette,
            Self::Decrease => IconName::Minus,
            Self::External => return Source::Data(ARROW_UP_RIGHT),
            Self::Increase => IconName::Plus,
            Self::Keyboard => return Source::Data(KEYBOARD),
            Self::Notifications => IconName::Bell,
            Self::Plugin => return Source::Data(PUZZLE),
            Self::Sliders => return Source::Data(SLIDERS_HORIZONTAL),
            Self::Multiplexer => return Source::Data(LAYOUT_GRID),
            Self::Hidden => IconName::EyeOff,
            Self::Visible => IconName::Eye,
            Self::Stepper => IconName::ChevronsUpDown,
            Self::Workshop => return Source::Data(HAMMER),
            Self::Sync => IconName::RotateCw,
            Self::Tip => return Source::Data(LIGHTBULB),
            Self::Hash => return Source::Data(HASH),
            Self::Braces => return Source::Data(BRACES),
            Self::QuotaLow => return Source::Data(GAUGE),
            Self::Projects => return Source::Data(BOX),
            Self::Panels => return Source::Data(PANEL_RIGHT),
            Self::Globe => return Source::Data(GLOBE),
            Self::Split => return Source::Data(COLUMNS_2),
            Self::MainCheckout => return Source::Data(HOUSE),
            Self::Worktree => return Source::Data(GIT_FORK),
            Self::Sessions => return Source::Data(MESSAGES_SQUARE),
            Self::SplitDown => return Source::Data(ROWS_2),
            Self::PaneZoom => return Source::Data(MAXIMIZE_2),
            Self::PaneRestore => return Source::Data(MINIMIZE_2),
            Self::Inbox => return Source::Data(INBOX),
            Self::Unread => return Source::Data(CIRCLE_DOT),
            Self::Draft => return Source::Data(PENCIL),
            Self::Research => return Source::Data(FLASK_CONICAL),
            Self::Handoff => return Source::Data(FORWARD),
            Self::Note => return Source::Data(STICKY_NOTE),
            Self::DocText => return Source::Data(FILE_TEXT),
            Self::Filter => return Source::Data(LIST_FILTER),
            Self::Sort => return Source::Data(ARROW_DOWN_WIDE_NARROW),
            Self::LinkDoc => return Source::Data(LINK_2),
            Self::PanelBottom => return Source::Data(PANEL_BOTTOM),
            Self::Download => return Source::Data(DOWNLOAD),
            Self::Update => return Source::Data(CIRCLE_ARROW_UP),
            Self::Export => return Source::Data(SHARE),
            Self::Import => return Source::Data(IMPORT),
            Self::Layers => return Source::Data(LAYERS),
            Self::Narrow => return Source::Data(FOLD_HORIZONTAL),
            Self::Widen => return Source::Data(UNFOLD_HORIZONTAL),
            Self::Wake => return Source::Data(ALARM_CLOCK),
            Self::ViewTriage => return Source::Data(INBOX),
            Self::ViewBoard => return Source::Data(SQUARE_KANBAN),
            Self::ViewTable => return Source::Data(TABLE_2),
        };
        Source::Name(name)
    }

    /// The asset-source path a named glyph loads from; `None` for embedded bytes.
    pub fn asset_path(self) -> Option<gpui::SharedString> {
        match self.source() {
            Source::Name(name) => Some(name.path()),
            Source::Data(_) => None,
        }
    }

    /// The glyph as a bare `svg()`, for a timed transformation the window runs without
    /// re-rendering the view.
    fn svg(self, size: Size) -> Svg {
        svg().data(svg_data(self, size))
    }
}

enum Source {
    Name(IconName),
    Data(&'static [u8]),
}

/// Coloured by the caller's `text_color`, as `currentColor` is in the webview.
pub fn icon(key: Key, size: Size) -> Glyph {
    let glyph = Glyph::new(svg_data(key, size), size);
    if key == Key::Loading {
        glyph.spinning()
    } else {
        glyph
    }
}

#[derive(Clone)]
enum GlyphData {
    Static(&'static [u8]),
    Owned(Rc<[u8]>),
}

impl GlyphData {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Owned(b) => b,
        }
    }
}

/// A still, square, one-colour glyph, redrawn on the pixel grid of the window that paints it
/// (`hint`). Its box is a whole number of device pixels, so the raster is never resampled.
#[derive(IntoElement)]
pub struct Glyph {
    data: GlyphData,
    style: StyleRefinement,
    transformation: Option<Transformation>,
    hinted: bool,
    spin: bool,
}

impl Glyph {
    pub(crate) fn new(data: &'static [u8], size: Size) -> Self {
        let glyph = Self {
            data: GlyphData::Static(data),
            style: StyleRefinement::default(),
            transformation: None,
            hinted: true,
            spin: false,
        };
        glyph.size(size.px())
    }

    fn spinning(mut self) -> Self {
        self.spin = true;
        self.hinted = false;
        self
    }

    /// For curved logos, which snapping edges to the grid would deform.
    pub(crate) fn unhinted(mut self) -> Self {
        self.hinted = false;
        self
    }

    pub fn transform(mut self, transformation: Transformation) -> Self {
        self.transformation = Some(transformation);
        self
    }

    pub fn rotate(self, radians: impl Into<Radians>) -> Self {
        self.transform(Transformation::rotate(radians))
    }

    /// The side of the glyph's box in `window`, when the style fixes it as a square.
    fn side(&self, window: &Window) -> Option<Pixels> {
        let pixels = |length: Option<Length>| match length? {
            Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(p))) => Some(p),
            Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Rems(r))) => {
                Some(r.to_pixels(window.rem_size()))
            }
            _ => None,
        };
        let width = pixels(self.style.size.width)?;
        (pixels(self.style.size.height)? == width).then_some(width)
    }

    /// For a gpui-component control that sizes its own icon: hinted for the `drawn` size the
    /// control gives it in `window`, keeping this glyph's stroke.
    pub fn for_control(mut self, drawn: Size, window: &Window) -> Icon {
        if self.hinted
            && let GlyphData::Static(raw) = self.data
        {
            let side = device_pixels(drawn.px().to_pixels(window.rem_size()), window);
            self.data = hinted(raw, side as u32);
        }
        self.into()
    }
}

impl Styled for Glyph {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Glyph {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let scale = window.scale_factor();
        let device = self
            .side(window)
            .filter(|_| self.hinted)
            .map(|side| device_pixels(side, window));
        let color = self.style.text.color;
        let mut element = svg();
        *element.style() = self.style;
        let element = element
            .flex_shrink_0()
            .text_color(color.unwrap_or_else(|| window.text_style().color));
        let element = match (device, &self.data) {
            (Some(device), GlyphData::Static(raw)) => {
                let bytes = hinted(raw, device as u32);
                element.size(px(device / scale)).data(bytes.as_slice())
            }
            (Some(device), data) => element.size(px(device / scale)).data(data.as_slice()),
            (None, data) => element.data(data.as_slice()),
        };
        if self.spin {
            return tracked_spinner_svg(element);
        }
        match self.transformation {
            Some(transformation) => element.with_transformation(transformation),
            None => element,
        }
        .into_any_element()
    }
}

/// gpui-component's controls take their own `Icon`, which draws the glyph unhinted; `for_control`
/// hints it for them.
impl From<Glyph> for Icon {
    fn from(glyph: Glyph) -> Self {
        debug_assert!(
            !glyph.spin,
            "Key::Loading cannot spin inside gpui_component::Icon"
        );
        let color = glyph.style.text.color;
        let mut icon = Icon::default().data(glyph.data.as_slice());
        *icon.style() = glyph.style;
        if let Some(transformation) = glyph.transformation {
            icon = icon.transform(transformation);
        }
        match color {
            Some(color) => Styled::text_color(icon, color),
            None => icon,
        }
    }
}

const MAX_HINTED: usize = 1024;

#[derive(Default)]
struct HintedCache {
    map: HashMap<(usize, u32), GlyphData>,
    order: VecDeque<(usize, u32)>,
}

/// `data` hinted for a `side` device-pixel box. Bounded thread-local cache keyed by the static
/// slice address so repeated frames neither lock a global mutex nor leak memory across zoom levels.
fn hinted(data: &'static [u8], side: u32) -> GlyphData {
    thread_local! {
        static CACHE: RefCell<HintedCache> = RefCell::new(HintedCache::default());
    }
    let key = (data.as_ptr() as usize, side);
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if let Some(found) = cache.map.get(&key) {
            return found.clone();
        }
        let built = hint(data, side).map_or(GlyphData::Static(data), |svg| {
            GlyphData::Owned(Rc::from(svg.into_boxed_slice()))
        });
        if cache.map.len() >= MAX_HINTED
            && let Some(old) = cache.order.pop_front()
        {
            cache.map.remove(&old);
        }
        cache.order.push_back(key);
        cache.map.insert(key, built.clone());
        built
    })
}

/// `<Spinner>`: the loading glyph turning once a second (`animate-spin`). The window turns it, so
/// a spinning row never re-renders its view.
pub fn spinner(size: Size, color: Hsla) -> impl IntoElement {
    spinner_with_stroke(size, size.stroke_width(), color)
}

/// Like [`spinner`], with an explicit SVG stroke width.
pub fn spinner_with_stroke(size: Size, stroke: &'static str, color: Hsla) -> impl IntoElement {
    tracked_spinner_svg(
        svg()
            .data(svg_data_with_stroke(Key::Loading, stroke))
            .flex_shrink_0()
            .size(size.px())
            .text_color(color),
    )
}

fn tracked_spinner_svg(element: Svg) -> AnyElement {
    let svg = element.with_timed_transformation(TimedTransformation::rotation(
        Duration::from_secs(1),
        Transformation::default(),
    ));
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    {
        TrackedSpinnerSvg(svg).into_any_element()
    }
    #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
    {
        svg.into_any_element()
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
struct TrackedSpinnerSvg(Svg);

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
impl gpui::Element for TrackedSpinnerSvg {
    type RequestLayoutState = <Svg as gpui::Element>::RequestLayoutState;
    type PrepaintState = <Svg as gpui::Element>::PrepaintState;

    fn id(&self) -> Option<gpui::ElementId> {
        self.0.id()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.0.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        self.0.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        crate::track::record_spinner(bounds, window, cx);
        self.0
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        )
    }
}

pub fn spinning(key: Key, size: Size, color: Hsla) -> impl IntoElement {
    key.svg(size)
        .flex_shrink_0()
        .size(size.px())
        .text_color(color)
        .with_timed_transformation(TimedTransformation::rotation(
            Duration::from_secs(1),
            Transformation::default(),
        ))
}

pub fn fading(key: Key, size: Size) -> impl IntoElement {
    Fading { key, size }
}

#[derive(IntoElement)]
struct Fading {
    key: Key,
    size: Size,
}

impl RenderOnce for Fading {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        self.key
            .svg(self.size)
            .flex_shrink_0()
            .size(self.size.px())
            .text_color(window.text_style().color)
            .with_timed_transformation(
                TimedTransformation::new(Duration::from_millis(1100))
                    .from(Transformation::default().with_alpha(0.35))
                    .to(Transformation::default())
                    .alternate()
                    .with_easing(Easing::EaseInOut),
            )
    }
}

/// `animate-work-pulse`'s swell to 1.05 and brightening to full, every 1.5s.
fn pulse() -> TimedTransformation {
    let pose =
        |scale: f32, alpha: f32| Transformation::scale(gpui::size(scale, scale)).with_alpha(alpha);
    TimedTransformation::new(Duration::from_millis(1500))
        .from(pose(0.95, 0.85))
        .to(pose(1.05, 1.))
        .alternate()
        .with_easing(Easing::EaseInOut)
}

/// `animate-work-pulse`. WebKit paints no `box-shadow` on the SVG, so neither does this. With no
/// `color` it takes the inherited text colour (a hover's too), as `currentColor` does.
pub fn work_pulse(key: Key, size: Size, color: Option<Hsla>) -> impl IntoElement {
    WorkPulse { key, size, color }
}

#[derive(IntoElement)]
struct WorkPulse {
    key: Key,
    size: Size,
    color: Option<Hsla>,
}

impl RenderOnce for WorkPulse {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        self.key
            .svg(self.size)
            .flex_shrink_0()
            .size(self.size.px())
            .text_color(self.color.unwrap_or_else(|| window.text_style().color))
            .with_timed_transformation(pulse())
    }
}

/// `animate-work-pulse`'s `box-shadow: 0 0 2px 0 currentColor`: a 6-unit dot whose glow fades
/// out to the edge of its 10-unit box.
const GLOW_DOT: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><defs><radialGradient id="g" cx="5" cy="5" r="5" gradientUnits="userSpaceOnUse"><stop offset="0.6" stop-opacity="0.6"/><stop offset="1" stop-opacity="0"/></radialGradient></defs><circle cx="5" cy="5" r="5" fill="url(#g)"/><circle cx="5" cy="5" r="3"/></svg>"#;

/// `AgentStateDot`: a filled dot, pulsing while the agent works; an `svg`, as only it animates.
/// The working dot's glow is in its svg, so it pulses with it and takes no layout.
pub fn dot(size: Rems, color: Hsla, working: bool) -> impl IntoElement {
    let dot = svg().flex_shrink_0().text_color(color);
    match working {
        true => dot
            .data(GLOW_DOT)
            .size(Rems(size.0 * 5. / 3.))
            .m(Rems(-size.0 / 3.))
            .with_timed_transformation(pulse()),
        false => dot.data(CIRCLE_FILLED).size(size),
    }
}

const STREAM_CURSOR: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 6 14"><rect width="6" height="14" rx="2"/></svg>"#;

/// `StreamCursor`: a 6x14 block on `animate-pulse` (full, half, full every 2s).
pub fn stream_cursor(color: Hsla) -> Svg {
    svg()
        .data(STREAM_CURSOR)
        .flex_shrink_0()
        .w(zpx(6.))
        .h(zpx(14.))
        .text_color(color)
        .with_timed_transformation(
            TimedTransformation::new(Duration::from_secs(2))
                .from(Transformation::default())
                .to(Transformation::default().with_alpha(0.5))
                .alternate()
                .with_easing(Easing::EaseInOut),
        )
}

const SHIMMER: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10" preserveAspectRatio="none"><defs><linearGradient id="g"><stop offset="0" stop-opacity="0"/><stop offset="0.5"/><stop offset="1" stop-opacity="0"/></linearGradient></defs><rect width="100" height="10" fill="url(#g)"/></svg>"#;

/// `.animate-shimmer::after`: a highlight sweeping `width` (its bar's, in window pixels) left to
/// right every 1.4s. The bar's `overflow_hidden` clips it.
pub fn shimmer(width: gpui::Pixels, color: Hsla) -> Svg {
    let at = |x| Transformation::translate(gpui::point(x, gpui::px(0.)));
    svg()
        .data(SHIMMER)
        .absolute()
        .inset_0()
        .size_full()
        .text_color(color)
        .with_timed_transformation(
            TimedTransformation::new(Duration::from_millis(1400))
                .from(at(-width))
                .to(at(width)),
        )
}
