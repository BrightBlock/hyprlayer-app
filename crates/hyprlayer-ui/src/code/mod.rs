//! Tree-sitter highlighting in the web's Shiki palette (`shikiHighlight.ts`), and code as a fenced
//! Markdown block, so tool input and output highlight and select like the prose around them.

use std::sync::{Arc, Once};

use gpui::{App, Hsla};
use gpui_component::highlighter::{HighlightTheme, LanguageRegistry};
use gpui_component::text::TextView;
use serde_json::{json, Value};

use crate::markdown::{self, Store};
use crate::theme::{Mode, Tokens};

/// Fence names models write that the registry knows by another name.
const ALIASES: [(&str, &str); 5] = [
    ("shell", "bash"),
    ("zsh", "bash"),
    ("console", "bash"),
    ("jsx", "javascript"),
    ("patch", "diff"),
];

/// `theme::install` hands this to gpui-component, whose TextViews and code editors all read it.
pub(crate) fn highlight_theme(mode: Mode, t: &Tokens) -> Arc<HighlightTheme> {
    let hex = |c: Hsla| serde_json::to_value(c).expect("Hsla serializes as hex");
    let color = |c: Hsla| json!({ "color": hex(c) });
    let theme: Value = json!({
        "name": "hyprlayer",
        "appearance": match mode {
            Mode::Dark => "dark",
            Mode::Light => "light",
        },
        "style": {
            "editor.foreground": hex(t.ink),
            "syntax": {
                "comment": { "color": hex(t.ink_dim), "font_style": "italic" },
                "keyword": color(t.accent),
                "tag": color(t.accent),
                "string": color(t.ok),
                "number": color(t.warn),
                "boolean": color(t.warn),
                "constant": color(t.warn),
                "function": color(t.brand),
                "type": color(t.brand_soft),
                "property": color(t.brand_soft),
                "attribute": color(t.brand_soft),
                "title": { "color": hex(t.ink), "font_weight": 700 },
                "emphasis": { "font_style": "italic" },
                "emphasis.strong": { "font_weight": 700 },
            },
        },
    });
    Arc::new(serde_json::from_value(theme).expect("the palette fits HighlightTheme"))
}

pub(crate) fn register_aliases() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let registry = LanguageRegistry::singleton();
        for (alias, name) in ALIASES {
            if let Some(config) = registry.language(name) {
                registry.register(alias, &config);
            }
        }
    });
}

/// `code` as one fenced block in `lang`, fenced longer than any backtick run inside it.
pub fn fenced(lang: &str, code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let lang = lang
        .split_whitespace()
        .next()
        .unwrap_or("")
        .replace('`', "");
    let newline = if code.ends_with('\n') { "" } else { "\n" };
    format!("{fence}{lang}\n{code}{newline}{fence}\n")
}

/// Tool input or output as a highlighted, selectable code block, kept in `store` under `id`.
pub fn block(store: &mut Store, id: &str, lang: &str, code: &str, cx: &mut App) -> TextView {
    let state = store.sync(id, &fenced(lang, code), cx);
    markdown::view(&state, cx)
}
