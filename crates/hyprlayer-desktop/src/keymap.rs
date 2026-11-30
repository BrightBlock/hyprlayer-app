//! `src/lib/keybindings/commands.ts` as GPUI actions. Chords keep that file's grammar, so each row
//! reads against the TypeScript one; `when` becomes the key context a view sets on its element.
//! A command fires only where a view handles its action, as `runCommand` needs a registered handler.

use std::rc::Rc;

use gpui::{actions, Action, App, KeyBinding, KeyBindingContextPredicate};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Navigation,
    View,
    Workspace,
    Terminal,
    Session,
    Library,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Always,
    Project,
    Workstream,
    Session,
}

impl When {
    /// The key context the owning view sets; a workstream page sits inside its project's.
    pub const fn context(self) -> &'static str {
        match self {
            Self::Always => "Desktop",
            Self::Project => "Project",
            Self::Workstream => "Workstream",
            Self::Session => "Session",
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
    DocNew "doc.new" "New Document" Library Always Some("mod+n"), Some("mod+n");
    HelpTour "help.tour" "Take the Tour" Help Always None, None;
    HelpWhatsNew "help.whatsNew" "What's New" Help Always None, None;
    HelpResumeTour "help.resumeTour" "Resume the Tour" Help Always None, None;
}

actions!(hyprlayer, [Dismiss]);

pub fn command(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// A `chord.ts` chord as a GPUI keystroke: `mod` is cmd on macOS and ctrl elsewhere.
pub fn keystroke(chord: &str, mac: bool) -> String {
    let parts: Vec<&str> = chord.split('+').collect();
    let (key, mods) = parts.split_last().expect("a chord names a key");
    // macOS and Linux report shift+punctuation as the shifted character with shift cleared;
    // Windows' keyboard mapper turns either spelling into that.
    let shifted = match *key {
        "backslash" => Some("|"),
        "bracketleft" => Some("{"),
        "bracketright" => Some("}"),
        "equal" => Some("+"),
        "minus" => Some("_"),
        "0" => Some(")"),
        _ => None,
    }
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

/// `formatChord`: how a chord reads in the UI, glyphs on macOS and labels elsewhere.
pub fn format_chord(chord: &str, mac: bool) -> String {
    let parts: Vec<&str> = chord.split('+').collect();
    let Some((key, mods)) = parts.split_last() else {
        return String::new();
    };
    let key = match (*key, mac) {
        ("enter", true) => "↩".to_string(),
        ("escape", true) => "⎋".to_string(),
        ("tab", true) => "⇥".to_string(),
        ("backspace", true) => "⌫".to_string(),
        ("delete", true) => "⌦".to_string(),
        ("up", true) => "↑".to_string(),
        ("down", true) => "↓".to_string(),
        ("left", true) => "←".to_string(),
        ("right", true) => "→".to_string(),
        ("pageup", true) => "⇞".to_string(),
        ("pagedown", true) => "⇟".to_string(),
        ("enter", false) => "Enter".to_string(),
        ("escape", false) => "Esc".to_string(),
        ("tab", false) => "Tab".to_string(),
        ("backspace", false) => "Backspace".to_string(),
        ("delete", false) => "Delete".to_string(),
        ("up", false) => "Up".to_string(),
        ("down", false) => "Down".to_string(),
        ("left", false) => "Left".to_string(),
        ("right", false) => "Right".to_string(),
        ("pageup", false) => "PgUp".to_string(),
        ("pagedown", false) => "PgDn".to_string(),
        ("space", _) => "Space".to_string(),
        (other, _) => keystroke(other, mac).to_uppercase(),
    };
    if mac {
        let glyphs: String = mods
            .iter()
            .map(|m| match *m {
                "mod" | "meta" => "⌘",
                "ctrl" => "⌃",
                "alt" => "⌥",
                "shift" => "⇧",
                _ => "",
            })
            .collect();
        format!("{glyphs}{key}")
    } else {
        let labels = mods.iter().map(|m| match *m {
            "mod" | "ctrl" => "Ctrl",
            "meta" => "Win",
            "alt" => "Alt",
            "shift" => "Shift",
            _ => "",
        });
        labels
            .chain([key.as_str()])
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("+")
    }
}

/// A command's default chord as it reads in the UI; empty when it has none.
pub fn chord_text(id: &str, mac: bool) -> String {
    command(id)
        .and_then(|cmd| chords(cmd, mac).first().copied())
        .map(|chord| format_chord(chord, mac))
        .unwrap_or_default()
}

/// `hasPrimaryModifier`: a chord of shift alone is left to a focused text field.
fn context(cmd: &Command, chord: &str) -> String {
    let primary = chord
        .split('+')
        .any(|p| matches!(p, "mod" | "meta" | "ctrl" | "alt"));
    let scope = cmd.when.context();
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

pub fn bind(cx: &mut App) {
    let mac = cfg!(target_os = "macos");
    // The shell's own popovers close on Escape too; a deeper handler (an input, a dialog) wins.
    let mut bindings = vec![
        KeyBinding::new("escape", Dismiss, Some("Overlay")),
        KeyBinding::new("escape", Dismiss, Some("Desktop")),
    ];
    for cmd in COMMANDS {
        for chord in chords(cmd, mac) {
            let ks = keystroke(chord, mac);
            let predicate = KeyBindingContextPredicate::parse(&context(cmd, chord))
                .map(Rc::new)
                .ok();
            let binding = KeyBinding::load(&ks, (cmd.action)(), predicate, false, None, cx)
                .unwrap_or_else(|e| panic!("{} binds {ks}: {e}", cmd.id));
            bindings.push(binding);
        }
    }
    cx.bind_keys(bindings);
}
