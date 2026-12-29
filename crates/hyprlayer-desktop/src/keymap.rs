//! `src/lib/keybindings/commands.ts` as GPUI actions. Chords keep that file's grammar, so each row
//! reads against the TypeScript one; `when` becomes the key context a view sets on its element.
//! A command fires only where a view handles its action, as `runCommand` needs a registered handler.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{Action, App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, actions};

/// `keybindings.overrides`: a command's chord in place of its defaults; `None` unbinds it.
pub type Overrides = HashMap<String, Option<String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Navigation,
    View,
    Workspace,
    Terminal,
    Session,
    Library,
    Review,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Always,
    Project,
    Workstream,
    Session,
    Review,
}

impl When {
    /// The key context the owning view sets; a workstream page sits inside its project's.
    pub const fn context(self) -> &'static str {
        match self {
            Self::Always => "Desktop",
            Self::Project => "Project",
            Self::Workstream => "Workstream",
            Self::Session => "Session",
            Self::Review => "Review",
        }
    }
}

pub struct Command {
    pub id: &'static str,
    pub label: &'static str,
    pub category: Category,
    pub when: When,
    pub mac: Option<&'static str>,
    pub other: Option<&'static str>,
    pub alternates_mac: &'static [&'static str],
    pub alternates_other: &'static [&'static str],
    pub action: fn() -> Box<dyn Action>,
}

macro_rules! commands {
    ($($action:ident $id:literal $label:literal $category:ident $when:ident $mac:expr, $other:expr $(, [$($am:literal),*], [$($ao:literal),*])?;)*) => {
        actions!(hyprlayer, [$($action),*]);

        pub const COMMANDS: &[Command] = &[$(Command {
            id: $id,
            label: $label,
            category: Category::$category,
            when: When::$when,
            mac: $mac,
            other: $other,
            alternates_mac: &[$($($am),*)?],
            alternates_other: &[$($($ao),*)?],
            action: || Box::new($action),
        }),*];
    };
}

commands! {
    SearchOpen "search.open" "Search Everything" Navigation Always Some("mod+p"), Some("mod+p");
    PromptsPalette "prompts.palette" "Prompt Library" Navigation Always Some("mod+k"), Some("mod+k");
    NavDashboard "nav.dashboard" "Go to Dashboard" Navigation Always Some("ctrl+1"), Some("alt+1");
    NavLibrary "nav.library" "Go to Library" Navigation Always Some("ctrl+2"), Some("alt+2");
    NavSettings "nav.settings" "Open Settings" Navigation Always Some("mod+comma"), Some("mod+comma");
    NavProjectDocs "nav.projectDocs" "Toggle Project Docs" Navigation Project Some("ctrl+3"), Some("alt+3");
    NavBack "nav.back" "Go Back" Navigation Always Some("mod+bracketleft"), Some("mod+bracketleft");
    ToggleProjectSidebar "view.toggleProjectSidebar" "Toggle Project Sidebar" View Always Some("mod+b"), Some("mod+b");
    ToggleChangesSidebar "view.toggleChangesSidebar" "Toggle Changes Sidebar" View Project Some("mod+shift+b"), Some("mod+shift+b");
    ToggleLeadPanel "view.toggleLeadPanel" "Toggle Lead Panel" View Project Some("mod+shift+l"), Some("mod+shift+l");
    LeadOpen "lead.open" "Open Lead Engineer" Navigation Project Some("mod+shift+e"), Some("mod+shift+e");
    ToggleArchivedAgents "view.toggleArchivedAgents" "Toggle Archived Sessions" View Workstream Some("mod+shift+a"), Some("mod+shift+a");
    ToggleMarkdownPreview "view.toggleMarkdownPreview" "Toggle Markdown Preview" View Workstream Some("mod+shift+v"), Some("mod+shift+v");
    ZoomIn "view.zoomIn" "Zoom In" View Always Some("mod+equal"), Some("mod+equal");
    ZoomOut "view.zoomOut" "Zoom Out" View Always Some("mod+minus"), Some("mod+minus");
    ZoomReset "view.zoomReset" "Reset Zoom" View Always Some("mod+0"), Some("mod+0");
    ProjectOpen "project.open" "Open Project" Workspace Always Some("mod+o"), Some("mod+o");
    TabNew "tab.new" "New Agent Tab" Workspace Project Some("mod+t"), Some("mod+t");
    TabArchive "tab.archive" "Close Agent Tab" Workspace Project Some("mod+w"), Some("mod+w");
    TabClose "tab.close" "Close Agent Tab & End Session" Workspace Project Some("mod+shift+w"), Some("mod+shift+w");
    TabReopen "tab.reopen" "Reopen Last Closed Agent Tab" Workspace Project Some("mod+shift+t"), Some("mod+shift+t");
    TabToggleSplit "tab.toggleSplit" "Split Pane Right" Workspace Project Some("mod+backslash"), Some("mod+backslash");
    PaneSplitDown "pane.splitDown" "Split Pane Down" Workspace Project Some("mod+shift+backslash"), Some("mod+shift+backslash");
    PaneClose "pane.close" "Close Pane (Keep Tabs)" Workspace Project None, None;
    PaneFocusLeft "pane.focusLeft" "Focus Pane Left" Workspace Project Some("mod+alt+left"), Some("mod+alt+left");
    PaneFocusRight "pane.focusRight" "Focus Pane Right" Workspace Project Some("mod+alt+right"), Some("mod+alt+right");
    PaneFocusUp "pane.focusUp" "Focus Pane Up" Workspace Project Some("mod+alt+up"), Some("mod+alt+up");
    PaneFocusDown "pane.focusDown" "Focus Pane Down" Workspace Project Some("mod+alt+down"), Some("mod+alt+down");
    TabNext "tab.next" "Next Agent Tab" Workspace Project Some("ctrl+tab"), Some("mod+pagedown"), ["mod+shift+bracketright"], ["mod+shift+bracketright"];
    TabPrev "tab.prev" "Previous Agent Tab" Workspace Project Some("ctrl+shift+tab"), Some("mod+pageup"), ["mod+shift+bracketleft"], ["mod+shift+bracketleft"];
    TabSelect1 "tab.select1" "Select Agent Tab 1" Workspace Project Some("mod+1"), Some("mod+1");
    TabSelect2 "tab.select2" "Select Agent Tab 2" Workspace Project Some("mod+2"), Some("mod+2");
    TabSelect3 "tab.select3" "Select Agent Tab 3" Workspace Project Some("mod+3"), Some("mod+3");
    TabSelect4 "tab.select4" "Select Agent Tab 4" Workspace Project Some("mod+4"), Some("mod+4");
    TabSelect5 "tab.select5" "Select Agent Tab 5" Workspace Project Some("mod+5"), Some("mod+5");
    TabSelect6 "tab.select6" "Select Agent Tab 6" Workspace Project Some("mod+6"), Some("mod+6");
    TabSelect7 "tab.select7" "Select Agent Tab 7" Workspace Project Some("mod+7"), Some("mod+7");
    TabSelect8 "tab.select8" "Select Agent Tab 8" Workspace Project Some("mod+8"), Some("mod+8");
    TabSelectLast "tab.selectLast" "Select Last Agent Tab" Workspace Project Some("mod+9"), Some("mod+9");
    WsNew "ws.new" "New Workstream" Workspace Project Some("mod+shift+n"), Some("mod+shift+n");
    WsCommit "ws.commit" "Commit" Workspace Workstream Some("mod+shift+enter"), Some("mod+shift+enter");
    WsShip "ws.ship" "Ship (open PR)" Workspace Workstream Some("mod+shift+p"), Some("mod+shift+p");
    WsReview "ws.review" "Review Changes" Workspace Workstream Some("mod+shift+r"), Some("mod+shift+r");
    WsCycleStage "ws.cycleStage" "Cycle Agent Stage" Workspace Workstream Some("shift+tab"), Some("shift+tab");
    TerminalOpen "terminal.open" "Toggle Terminal & Scripts Dock" Terminal Workstream Some("mod+backquote"), Some("mod+backquote");
    TerminalToggleFullscreen "terminal.toggleFullscreen" "Toggle Dock Full Height" Terminal Workstream Some("mod+shift+f"), Some("mod+shift+f");
    TerminalZoomIn "terminal.zoomIn" "Increase Terminal Font Size" Terminal Project Some("mod+shift+equal"), Some("mod+shift+equal");
    TerminalZoomOut "terminal.zoomOut" "Decrease Terminal Font Size" Terminal Project Some("mod+shift+minus"), Some("mod+shift+minus");
    TerminalZoomReset "terminal.zoomReset" "Reset Terminal Font Size" Terminal Project Some("mod+shift+0"), Some("mod+shift+0");
    ScriptsRun "scripts.run" "Run / Stop Workstream Run" Terminal Workstream Some("mod+r"), Some("mod+r");
    SessionStop "session.stop" "Stop / Interrupt Turn" Session Session Some("mod+period"), Some("mod+period");
    SessionClear "session.clear" "Clear Context (end session)" Session Session Some("mod+shift+k"), Some("mod+shift+k");
    SessionTogglePlan "session.togglePlan" "Show / Hide Tasks" Session Session Some("mod+shift+j"), Some("mod+shift+j");
    SessionHistoryPrev "session.historyPrev" "Recall Previous Prompt" Session Session Some("alt+up"), Some("alt+up");
    SessionHistoryNext "session.historyNext" "Recall Next Prompt" Session Session Some("alt+down"), Some("alt+down");
    SessionScrollPageUp "session.scrollPageUp" "Scroll Transcript Page Up" Session Session Some("pageup"), Some("pageup");
    SessionScrollPageDown "session.scrollPageDown" "Scroll Transcript Page Down" Session Session Some("pagedown"), Some("pagedown");
    SessionScrollTop "session.scrollTop" "Scroll Transcript to Top" Session Session Some("mod+up"), Some("ctrl+home"), ["ctrl+home"], [];
    SessionScrollBottom "session.scrollBottom" "Scroll Transcript to Bottom" Session Session Some("mod+down"), Some("ctrl+end"), ["ctrl+end"], [];
    DocNew "doc.new" "New Document" Library Always Some("mod+n"), Some("mod+n");
    ReviewDown "review.down" "Move Down" Review Review Some("down"), Some("down"), ["j"], ["j"];
    ReviewUp "review.up" "Move Up" Review Review Some("up"), Some("up"), ["k"], ["k"];
    ReviewLeft "review.left" "Move Left: New Side, Old Side, Files" Review Review Some("left"), Some("left"), ["h"], ["h"];
    ReviewRight "review.right" "Move Right: Files, Diff, New Side" Review Review Some("right"), Some("right"), ["l"], ["l"];
    ReviewPageDown "review.pageDown" "Page Down" Review Review Some("pagedown"), Some("pagedown");
    ReviewPageUp "review.pageUp" "Page Up" Review Review Some("pageup"), Some("pageup");
    ReviewFirst "review.first" "Go to Top" Review Review Some("home"), Some("home"), ["mod+up"], ["ctrl+home"];
    ReviewLast "review.last" "Go to Bottom" Review Review Some("end"), Some("end"), ["mod+down"], ["ctrl+end"];
    ReviewNextFile "review.nextFile" "Next File" Review Review Some("bracketright"), Some("bracketright"), ["ctrl+tab"], ["mod+pagedown"];
    ReviewPrevFile "review.prevFile" "Previous File" Review Review Some("bracketleft"), Some("bracketleft"), ["ctrl+shift+tab"], ["mod+pageup"];
    ReviewNextChange "review.nextChange" "Next Change" Review Review Some("n"), Some("n"), ["f7"], ["f7"];
    ReviewPrevChange "review.prevChange" "Previous Change" Review Review Some("p"), Some("p"), ["shift+f7"], ["shift+f7"];
    ReviewNextComment "review.nextComment" "Next Comment" Review Review Some("shift+n"), Some("shift+n"), ["f8"], ["f8"];
    ReviewPrevComment "review.prevComment" "Previous Comment" Review Review Some("shift+p"), Some("shift+p"), ["shift+f8"], ["shift+f8"];
    ReviewOpen "review.open" "Open File, Show Lines or Show Comment" Review Review Some("enter"), Some("enter");
    ReviewFilter "review.filter" "Filter Files" Review Review Some("slash"), Some("slash"), ["mod+f"], ["mod+f"];
    ReviewComment "review.comment" "Comment on Line" Review Review Some("c"), Some("c");
    ReviewReply "review.reply" "Reply" Review Review Some("r"), Some("r");
    ReviewEdit "review.edit" "Edit Comment" Review Review Some("e"), Some("e");
    ReviewDelete "review.delete" "Delete Comment or Draft" Review Review Some("d"), Some("d");
    ReviewResolve "review.resolve" "Resolve / Reopen" Review Review Some("x"), Some("x");
    ReviewViewedNext "review.viewedNext" "Mark Viewed, Next File" Review Review Some("v"), Some("v");
    ReviewViewed "review.viewed" "Mark / Unmark Viewed" Review Review Some("shift+v"), Some("shift+v");
    ReviewViewedAll "review.viewedAll" "Mark All Viewed" Review Review Some("shift+a"), Some("shift+a");
    ReviewSubmit "review.submit" "Submit Review" Review Review Some("s"), Some("s");
    ReviewSend "review.send" "Send Comment or Review" Review Review Some("mod+enter"), Some("mod+enter");
    ReviewVerdictNext "review.verdictNext" "Next Verdict" Review Review Some("alt+down"), Some("alt+down");
    ReviewVerdictPrev "review.verdictPrev" "Previous Verdict" Review Review Some("alt+up"), Some("alt+up");
    ReviewResend "review.resend" "Resend Undelivered Review" Review Review Some("shift+s"), Some("shift+s");
    ReviewLayout "review.layout" "Toggle Unified / Side by Side" Review Review Some("m"), Some("m");
    ReviewGroupBy "review.groupBy" "Toggle Group by Plan Task / Folder" Review Review Some("g"), Some("g");
    ReviewPlanTab "review.planTab" "Switch Files / Plan" Review Review Some("t"), Some("t");
    ReviewOpenFile "review.openFile" "Open File in Editor" Review Review Some("o"), Some("o");
    ReviewOpenPlan "review.openPlan" "Open Plan Document" Review Review Some("shift+o"), Some("shift+o");
    ReviewBack "review.back" "Back One Step" Review Review Some("escape"), Some("escape");
    ReviewClose "review.close" "Close Review" Review Review Some("mod+w"), Some("mod+w");
    ReviewKeys "review.keys" "Show Review Shortcuts" Review Review Some("shift+slash"), Some("shift+slash");
    HelpTour "help.tour" "Take the Tour" Help Always None, None;
    HelpWhatsNew "help.whatsNew" "What's New" Help Always None, None;
    HelpResumeTour "help.resumeTour" "Resume the Tour" Help Always None, None;
}

actions!(
    hyprlayer,
    [
        Dismiss,
        OpenSettings,
        SessionScrollTopIfEmpty,
        SessionScrollBottomIfEmpty,
    ]
);

pub fn command(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// A `chord.ts` chord as a GPUI keystroke: `mod` is cmd on macOS and ctrl elsewhere.
pub fn keystroke(chord: &str, mac: bool) -> String {
    let parts: Vec<&str> = chord.split('+').collect();
    let (key, mods) = parts.split_last().expect("a chord names a key");
    // macOS and Linux report shift+punctuation as the shifted character with shift cleared;
    // Windows' keyboard mapper turns either spelling into that.
    let shifted = SHIFTED
        .iter()
        .find(|(_, base)| base == key)
        .map(|(c, _)| *c)
        .filter(|_| mods.contains(&"shift"));
    let key = shifted.unwrap_or(match *key {
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "bracketleft" => "[",
        "bracketright" => "]",
        "semicolon" => ";",
        "quote" => "'",
        "backquote" => "`",
        "minus" => "-",
        "equal" => "=",
        other => other,
    });
    mods.iter()
        .filter(|m| shifted.is_none() || **m != "shift")
        .map(|m| match *m {
            "mod" if mac => "cmd",
            "mod" => "ctrl",
            "meta" => "cmd",
            other => other,
        })
        .chain([key])
        .collect::<Vec<_>>()
        .join("-")
}

/// A command's default chord as it reads in the UI; empty when it has none.
pub fn chord_text(id: &str, mac: bool) -> String {
    command(id)
        .and_then(|cmd| chords(cmd, mac).first().copied())
        .map(|chord| format_chord(chord, mac))
        .unwrap_or_default()
}

const COMPOSER_SCROLL_CONTEXT: &str = "(Session && !Input) || (Composer > Input)";

const COMPOSER_SCROLL_COMMANDS: &[&str] = &[
    "session.scrollPageUp",
    "session.scrollPageDown",
    "session.scrollTop",
    "session.scrollBottom",
];

fn is_nav_key(chord: &str) -> bool {
    chord
        .rsplit('+')
        .next()
        .is_some_and(|k| matches!(k, "pageup" | "pagedown" | "home" | "end"))
}

const REVIEW_TYPING_CONTEXT: &str = "(Review && !Input) || (Review > Input)";

const REVIEW_TYPING_COMMANDS: &[&str] =
    &["review.send", "review.verdictNext", "review.verdictPrev"];

const IDLE_IN_REVIEW: &[&str] = &[
    "tab.archive",
    "tab.close",
    "tab.next",
    "tab.prev",
    "ws.cycleStage",
    "session.clear",
    "session.historyPrev",
    "session.historyNext",
    "session.scrollPageUp",
    "session.scrollPageDown",
    "session.scrollTop",
    "session.scrollBottom",
];

fn has_primary_modifier(chord: &str) -> bool {
    chord
        .split('+')
        .any(|p| matches!(p, "mod" | "meta" | "ctrl" | "alt"))
}

fn is_function_key(chord: &str) -> bool {
    chord
        .rsplit('+')
        .next()
        .and_then(|k| k.strip_prefix('f'))
        .is_some_and(|n| n.parse::<u8>().is_ok())
}

pub fn accepts(cmd: &Command, chord: &str) -> bool {
    !REVIEW_TYPING_COMMANDS.contains(&cmd.id)
        || has_primary_modifier(chord)
        || is_function_key(chord)
}

fn overlap(a: &Command, b: &Command) -> bool {
    match (a.when, b.when) {
        (When::Review, When::Review) => true,
        (When::Review, _) => !IDLE_IN_REVIEW.contains(&b.id),
        (_, When::Review) => !IDLE_IN_REVIEW.contains(&a.id),
        _ => true,
    }
}

/// `hasPrimaryModifier`: a chord of shift alone is left to a focused text field.
/// Transcript scroll commands also match `Composer > Input` so they outrank gpui-component's
/// `Input` bindings while staying out of other inputs (dialogs, search, questions).
const PRACTICE_COMMANDS: &[&str] = &["view.zoomIn", "view.zoomOut", "view.zoomReset"];

fn context(cmd: &Command, chord: &str) -> String {
    let primary =
        has_primary_modifier(chord) || (cmd.when == When::Review && is_function_key(chord));
    if primary && REVIEW_TYPING_COMMANDS.contains(&cmd.id) {
        return REVIEW_TYPING_CONTEXT.to_string();
    }
    if COMPOSER_SCROLL_COMMANDS.contains(&cmd.id) && (primary || is_nav_key(chord)) {
        return COMPOSER_SCROLL_CONTEXT.to_string();
    }
    let scope = cmd.when.context();
    // WHY: the composer's `Input` binds shift-tab to outdent, so the stage cycle must match inside it.
    if cmd.id == "ws.cycleStage" {
        return format!("({scope} && !Input) || (Composer > Input)");
    }
    if PRACTICE_COMMANDS.contains(&cmd.id) {
        return if primary {
            format!("{scope} || Practice")
        } else {
            format!("({scope} || Practice) && !Input")
        };
    }
    if primary {
        scope.to_string()
    } else {
        format!("{scope} && !Input")
    }
}

pub fn chords(cmd: &Command, mac: bool) -> Vec<&'static str> {
    let (main, alternates) = if mac {
        (cmd.mac, cmd.alternates_mac)
    } else {
        (cmd.other, cmd.alternates_other)
    };
    main.into_iter().chain(alternates.iter().copied()).collect()
}

/// `chord.ts`' shifted characters and the key each is shift plus.
const SHIFTED: [(&str, &str); 21] = [
    ("{", "bracketleft"),
    ("}", "bracketright"),
    (":", "semicolon"),
    ("\"", "quote"),
    ("~", "backquote"),
    ("_", "minus"),
    ("+", "equal"),
    ("|", "backslash"),
    ("<", "comma"),
    (">", "period"),
    ("?", "slash"),
    ("!", "1"),
    ("@", "2"),
    ("#", "3"),
    ("$", "4"),
    ("%", "5"),
    ("^", "6"),
    ("&", "7"),
    ("*", "8"),
    ("(", "9"),
    (")", "0"),
];

const PUNCT: [(&str, &str); 12] = [
    (",", "comma"),
    (".", "period"),
    ("/", "slash"),
    ("\\", "backslash"),
    ("[", "bracketleft"),
    ("]", "bracketright"),
    (";", "semicolon"),
    ("'", "quote"),
    ("`", "backquote"),
    ("-", "minus"),
    ("=", "equal"),
    (" ", "space"),
];

const MOD_ORDER: [&str; 5] = ["mod", "meta", "ctrl", "alt", "shift"];

/// `normalizeChord`: lower case, modifiers in one order, the last key wins.
pub fn normalize_chord(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let parts: Vec<&str> = lower
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let key = parts.iter().rev().find(|p| !MOD_ORDER.contains(p)).copied();
    MOD_ORDER
        .into_iter()
        .filter(|m| parts.contains(m))
        .chain(key)
        .collect::<Vec<_>>()
        .join("+")
}

fn has_key(chord: &str) -> bool {
    chord
        .split('+')
        .any(|p| !p.is_empty() && !MOD_ORDER.contains(&p))
}

/// `eventToChord`: `None` for a bare modifier.
pub fn chord_from(keystroke: &Keystroke, mac: bool) -> Option<String> {
    let key = keystroke.key.as_str();
    if matches!(
        key,
        "" | "shift" | "control" | "alt" | "platform" | "function" | "capslock"
    ) {
        return None;
    }
    let shifted = SHIFTED
        .iter()
        .find(|(c, _)| *c == key)
        .map(|(_, base)| *base);
    let token = shifted
        .or_else(|| PUNCT.iter().find(|(c, _)| *c == key).map(|(_, t)| *t))
        .map_or_else(|| key.to_lowercase(), str::to_string);
    let m = &keystroke.modifiers;
    let (primary, other) = if mac {
        ((m.platform, "mod"), (m.control, "ctrl"))
    } else {
        ((m.control, "mod"), (m.platform, "meta"))
    };
    let mods = [
        primary,
        other,
        (m.alt, "alt"),
        (m.shift || shifted.is_some(), "shift"),
    ];
    let chord: Vec<&str> = mods
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, name)| *name)
        .chain([token.as_str()])
        .collect();
    Some(normalize_chord(&chord.join("+")))
}

/// `formatChord`: glyphs on macOS, `Ctrl+Shift+K` elsewhere.
pub fn format_chord(chord: &str, mac: bool) -> String {
    if chord == "shift+slash" {
        return "?".to_string();
    }
    let parts: Vec<&str> = chord.split('+').collect();
    let (key, mods) = parts.split_last().unwrap_or((&"", &[]));
    let named = |mac_glyph: &'static str, other: &'static str| if mac { mac_glyph } else { other };
    let key = match *key {
        "enter" => named("↩", "Enter").to_string(),
        "escape" => named("⎋", "Esc").to_string(),
        "tab" => named("⇥", "Tab").to_string(),
        "backspace" => named("⌫", "Backspace").to_string(),
        "delete" => named("⌦", "Delete").to_string(),
        "space" => "Space".to_string(),
        "up" => named("↑", "Up").to_string(),
        "down" => named("↓", "Down").to_string(),
        "left" => named("←", "Left").to_string(),
        "right" => named("→", "Right").to_string(),
        "pageup" => named("⇞", "PgUp").to_string(),
        "pagedown" => named("⇟", "PgDn").to_string(),
        "home" => named("↖", "Home").to_string(),
        "end" => named("↘", "End").to_string(),
        other => PUNCT
            .iter()
            .find(|(_, t)| *t == other)
            .map_or_else(|| other.to_uppercase(), |(c, _)| c.to_string()),
    };
    let mods = mods.iter().map(|m| match (*m, mac) {
        ("mod" | "meta", true) => "⌘",
        ("ctrl", true) => "⌃",
        ("alt", true) => "⌥",
        ("shift", true) => "⇧",
        ("mod" | "ctrl", false) => "Ctrl",
        ("meta", false) => "Win",
        ("alt", false) => "Alt",
        ("shift", false) => "Shift",
        _ => "",
    });
    if mac {
        mods.chain([key.as_str()]).collect()
    } else {
        mods.chain([key.as_str()])
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("+")
    }
}

/// `resolveChord`: an override replaces the default, and `None` leaves the command unbound.
pub fn effective_chord(cmd: &Command, overrides: &Overrides, mac: bool) -> Option<String> {
    match overrides.get(cmd.id) {
        Some(chord) => chord.as_deref().map(normalize_chord).filter(|c| has_key(c)),
        None => (if mac { cmd.mac } else { cmd.other }).map(normalize_chord),
    }
}

/// `resolveAlternates`: any override drops them.
pub fn effective_alternates(cmd: &Command, overrides: &Overrides, mac: bool) -> Vec<String> {
    if overrides.contains_key(cmd.id) {
        return Vec::new();
    }
    let alternates = if mac {
        cmd.alternates_mac
    } else {
        cmd.alternates_other
    };
    alternates.iter().map(|c| normalize_chord(c)).collect()
}

/// `conflictsFor`: the other commands `chord` already fires.
pub fn conflicts(
    chord: &str,
    self_id: &str,
    overrides: &Overrides,
    mac: bool,
) -> Vec<&'static Command> {
    let chord = normalize_chord(chord);
    if chord.is_empty() {
        return Vec::new();
    }
    let this = command(self_id);
    COMMANDS
        .iter()
        .filter(|cmd| {
            cmd.id != self_id
                && this.is_none_or(|this| overlap(this, cmd))
                && (effective_chord(cmd, overrides, mac).as_deref() == Some(chord.as_str())
                    || effective_alternates(cmd, overrides, mac).contains(&chord))
        })
        .collect()
}

/// `reserved.ts`: chords the OS may take first.
pub fn is_reserved(chord: &str, mac: bool) -> bool {
    let reserved: &[&str] = if mac {
        &[
            "mod+q",
            "mod+h",
            "mod+m",
            "mod+space",
            "mod+tab",
            "mod+shift+q",
            "mod+shift+3",
            "mod+shift+4",
        ]
    } else {
        &[
            "mod+tab",
            "alt+f4",
            "alt+tab",
            "ctrl+alt+delete",
            "mod+shift+escape",
        ]
    };
    let chord = normalize_chord(chord);
    !chord.is_empty() && reserved.iter().any(|r| normalize_chord(r) == chord)
}

/// The command bindings, each override in place of its command's defaults.
fn command_bindings(overrides: &Overrides, cx: &App) -> Vec<KeyBinding> {
    let mac = cfg!(target_os = "macos");
    let empty_draft = [
        (
            "session.scrollTop",
            "home",
            SessionScrollTopIfEmpty.boxed_clone(),
        ),
        (
            "session.scrollBottom",
            "end",
            SessionScrollBottomIfEmpty.boxed_clone(),
        ),
    ]
    .into_iter()
    .filter(|(id, _, _)| !overrides.contains_key(*id))
    .map(|(_, ks, action)| {
        let predicate = KeyBindingContextPredicate::parse(COMPOSER_SCROLL_CONTEXT)
            .map(Rc::new)
            .ok();
        KeyBinding::load(ks, action, predicate, false, None, cx)
            .unwrap_or_else(|e| panic!("empty-draft {ks}: {e}"))
    });
    COMMANDS
        .iter()
        .flat_map(|cmd| {
            let custom = overrides.contains_key(cmd.id);
            let chords: Vec<String> = if custom {
                effective_chord(cmd, overrides, mac).into_iter().collect()
            } else {
                chords(cmd, mac).into_iter().map(str::to_string).collect()
            };
            chords.into_iter().map(move |chord| (cmd, custom, chord))
        })
        .filter_map(|(cmd, custom, chord)| {
            let ks = keystroke(&chord, mac);
            let predicate = KeyBindingContextPredicate::parse(&context(cmd, &chord))
                .map(Rc::new)
                .ok();
            match KeyBinding::load(&ks, (cmd.action)(), predicate, false, None, cx) {
                Ok(binding) => Some(binding),
                // An override is the user's data, so a bad one is skipped rather than fatal.
                Err(e) if custom => {
                    log::warn!("{} skips the override {chord}: {e}", cmd.id);
                    None
                }
                Err(e) => panic!("{} binds {ks}: {e}", cmd.id),
            }
        })
        .chain(empty_draft)
        .collect()
}

/// The overrides the keymap was last built from.
#[derive(Default)]
struct Applied(Overrides);

impl Global for Applied {}

pub fn bind(cx: &mut App) {
    let commands = command_bindings(&Overrides::new(), cx);
    // The shell's own popovers close on Escape too; a deeper handler (an input, a dialog) wins.
    let dismiss = [
        KeyBinding::new("escape", Dismiss, Some("Overlay")),
        KeyBinding::new("escape", Dismiss, Some("Desktop")),
        KeyBinding::new("escape", Dismiss, Some("Practice")),
    ];
    cx.bind_keys(dismiss.into_iter().chain(commands));
    cx.set_global(Applied::default());
}

/// `effectiveChord` for a hint: the chord `id` is bound to now, as the keymap shows it.
pub fn shown_chord(id: &str, cx: &App) -> Option<String> {
    let overrides = cx
        .try_global::<Applied>()
        .map(|a| a.0.clone())
        .unwrap_or_default();
    let mac = cfg!(target_os = "macos");
    command(id)
        .and_then(|cmd| effective_chord(cmd, &overrides, mac))
        .map(|chord| format_chord(&chord, mac))
}

pub fn shown_chords(cmd: &Command, cx: &App) -> Vec<String> {
    let none = Overrides::new();
    let overrides = cx.try_global::<Applied>().map_or(&none, |a| &a.0);
    let mac = cfg!(target_os = "macos");
    effective_chord(cmd, overrides, mac)
        .into_iter()
        .chain(effective_alternates(cmd, overrides, mac))
        .map(|chord| format_chord(&chord, mac))
        .collect()
}

/// Rebuilds the command bindings from `overrides` in their place, keeping every other binding.
pub fn rebind(overrides: &Overrides, cx: &mut App) {
    let applied = cx.try_global::<Applied>().map(|a| &a.0);
    if applied.map_or(overrides.is_empty(), |a| a == overrides) {
        return;
    }
    let ours: HashSet<&str> = COMMANDS
        .iter()
        .map(|c| (c.action)().name())
        .chain([
            SessionScrollTopIfEmpty.name(),
            SessionScrollBottomIfEmpty.name(),
        ])
        .collect();
    let mut rebuilt = Some(command_bindings(overrides, cx));
    let mut next = Vec::new();
    for binding in cx.key_bindings().borrow().bindings() {
        if !ours.contains(binding.action().name()) {
            next.push(binding.clone());
        } else if let Some(commands) = rebuilt.take() {
            next.extend(commands);
        }
    }
    next.extend(rebuilt.into_iter().flatten());
    cx.clear_key_bindings();
    cx.bind_keys(next);
    cx.set_global(Applied(overrides.clone()));
}
