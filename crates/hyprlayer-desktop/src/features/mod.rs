pub(crate) mod account;
pub mod agents;
pub(crate) mod archive;
pub(crate) mod board;
pub(crate) mod changes;
pub(crate) mod dashboard;
pub(crate) mod files;
pub(crate) mod goals;
pub(crate) mod hosts;
pub(crate) mod lead;
pub mod library;
pub mod onboarding;
pub(crate) mod open_in;
pub mod plan;
pub mod projects;
pub mod prompts;
pub(crate) mod quick_settings;
pub mod review;
pub(crate) mod scripts;
pub(crate) mod search;
pub mod session;
pub(crate) mod session_extras;
pub mod settings;
pub(crate) mod statusbar;
pub(crate) mod system;
pub mod terminal;
pub mod tour;
pub(crate) mod web;
pub mod workshop;
pub(crate) mod workstreams;

/// Quick settings' links, each opened by the feature that owns its page (`main.tsx`'s seams).
pub fn register(cx: &mut gpui::App) {
    system::register(cx);
    crate::update::register(cx);
    projects::remove::register(cx);
    use quick_settings::{register, Destination};
    use settings::Section;
    register(
        Destination::Workshop,
        |n, _, cx| n.open_workshop(workshop::Section::default(), None, cx),
        cx,
    );
    register(
        Destination::Archived,
        |n, window, cx| n.open_archive(window, cx),
        cx,
    );
    register(
        Destination::Servers,
        |n, _, cx| n.open_settings(Section::Servers, None, cx),
        cx,
    );
    register(
        Destination::Tour,
        |n, _, cx| tour::with(n, cx, tour::Tour::take_the_tour),
        cx,
    );
    register(
        Destination::WhatsNew,
        |n, _, cx| tour::with(n, cx, tour::Tour::show_whats_new),
        cx,
    );
    register(
        Destination::Keyboard,
        |n, _, cx| n.open_settings(Section::Keyboard, None, cx),
        cx,
    );
    register(
        Destination::AllSettings,
        |n, _, cx| n.open_settings(Section::General, None, cx),
        cx,
    );
}
