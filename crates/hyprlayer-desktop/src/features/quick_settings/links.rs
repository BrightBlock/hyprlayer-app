//! The popover's links as one table, each destination opened by whatever its owning feature
//! registers (`main.tsx`'s seams); one nothing registered for yet renders disabled.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, Context, Global, Window};
use hyprlayer_ui::icon::Key;

use crate::navigation::Navigation;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Destination {
    Workshop,
    Servers,
    Archived,
    Tour,
    WhatsNew,
    Keyboard,
    AllSettings,
}

impl Destination {
    pub fn id(self) -> &'static str {
        match self {
            Self::Workshop => "workshop",
            Self::Servers => "servers",
            Self::Archived => "archived",
            Self::Tour => "tour",
            Self::WhatsNew => "whats-new",
            Self::Keyboard => "keyboard",
            Self::AllSettings => "all-settings",
        }
    }
}

pub struct Link {
    pub to: Destination,
    pub icon: Option<Key>,
    pub label: &'static str,
    pub chevron: bool,
}

const fn link(to: Destination, icon: Option<Key>, label: &'static str, chevron: bool) -> Link {
    Link {
        to,
        icon,
        label,
        chevron,
    }
}

/// Between the toggles' divider and Help's.
pub const PLACES: [Link; 3] = [
    link(
        Destination::Workshop,
        Some(Key::Workshop),
        "Workshop",
        false,
    ),
    link(Destination::Servers, Some(Key::Server), "Servers", false),
    link(
        Destination::Archived,
        Some(Key::Archive),
        "Archived worktrees",
        true,
    ),
];

pub const HELP: [Link; 3] = [
    link(Destination::Tour, Some(Key::Run), "Take the tour", false),
    link(
        Destination::WhatsNew,
        Some(Key::Queued),
        "What’s new",
        false,
    ),
    link(
        Destination::Keyboard,
        Some(Key::Keyboard),
        "Keyboard shortcuts",
        false,
    ),
];

pub const ALL_SETTINGS: Link = link(Destination::AllSettings, None, "All settings", true);

pub type Go = Rc<dyn Fn(&mut Navigation, &mut Window, &mut Context<Navigation>)>;

#[derive(Default)]
struct Destinations(HashMap<Destination, Go>);

impl Global for Destinations {}

pub fn register(
    to: Destination,
    go: impl Fn(&mut Navigation, &mut Window, &mut Context<Navigation>) + 'static,
    cx: &mut App,
) {
    cx.default_global::<Destinations>()
        .0
        .insert(to, Rc::new(go));
}

pub fn opener(to: Destination, cx: &App) -> Option<Go> {
    cx.try_global::<Destinations>()?.0.get(&to).cloned()
}

fn plural(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// `workshopMeta`.
pub fn workshop_meta(agents: Option<usize>, skills: Option<usize>) -> String {
    match (agents, skills) {
        (Some(a), Some(s)) => format!("{} · {}", plural(a, "agent"), plural(s, "skill")),
        _ => "—".into(),
    }
}

/// `serversMeta`.
pub fn servers_meta(total: usize, unreachable: usize) -> String {
    if unreachable > 0 {
        format!("{total} · {unreachable} offline")
    } else {
        total.to_string()
    }
}

/// The Archived row's `count · size`, the size only once something takes space.
pub fn archived_meta(count: usize, bytes: f64) -> String {
    if bytes > 0.0 {
        format!("{count} · {}", format_bytes(bytes))
    } else {
        count.to_string()
    }
}

/// `formatBytes`: decimal units, never "1000 MB" where "1.0 GB" fits.
pub fn format_bytes(bytes: f64) -> String {
    const UNITS: [(f64, &str, usize); 4] = [
        (1e12, "TB", 1),
        (1e9, "GB", 1),
        (1e6, "MB", 0),
        (1e3, "KB", 0),
    ];
    if !bytes.is_finite() || bytes < 1e3 {
        return format!("{} B", bytes.max(0.0).round());
    }
    let at = UNITS
        .iter()
        .position(|(size, _, _)| bytes >= *size)
        .unwrap_or(UNITS.len() - 1);
    let rounds_up = |i: usize| {
        let (size, _, digits) = UNITS[i];
        let scale = 10f64.powi(digits as i32);
        (bytes / size * scale).round() / scale >= 1000.0
    };
    let (size, suffix, digits) = UNITS[if at > 0 && rounds_up(at) { at - 1 } else { at }];
    format!("{:.*} {suffix}", digits, bytes / size)
}
