pub mod account;
pub mod agents;
pub mod archive;
pub mod board;
pub mod changes;
pub mod dashboard;
pub mod files;
pub mod goals;
pub mod hosts;
pub mod lead;
pub mod library;
pub mod onboarding;
pub mod open_in;
pub mod plan;
pub mod projects;
pub mod prompts;
pub mod quick_settings;
pub mod review;
pub mod scripts;
pub mod search;
pub mod session;
pub mod session_extras;
pub mod settings;
pub mod statusbar;
pub mod system;
pub mod terminal;
pub mod tour;
pub mod web;
pub mod workshop;
pub mod workstreams;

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
