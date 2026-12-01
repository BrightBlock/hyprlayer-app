//! The doc and file editors: gpui-component's code editor set up the app's way. The desktop owns
//! saving and dirty state.

use gpui::{App, AppContext as _, Entity, Window};
use gpui_component::input::{Editor, EditorState, GutterStyle, TabSize};

use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

/// The registry name of a grammar this crate enables (`Cargo.toml`), by file name or extension.
pub fn language_for_path(path: &str) -> Option<&'static str> {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    match name.as_str() {
        "cargo.lock" | "uv.lock" | "poetry.lock" => Some("toml"),
        ".bashrc" | ".bash_profile" | ".zshrc" | ".zprofile" | ".profile" | ".envrc" => {
            Some("bash")
        }
        name => name.rsplit_once('.').and_then(|(_, ext)| by_extension(ext)),
    }
}

fn by_extension(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "json" | "jsonc" => "json",
        "py" | "pyi" => "python",
        "go" => "go",
        "sh" | "bash" | "zsh" => "bash",
        "css" => "css",
        "html" | "htm" => "html",
        "md" | "markdown" | "mdx" => "markdown",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "diff" | "patch" => "diff",
        _ => return None,
    })
}

/// gofmt indents with tabs; the rest follow their formatters' default width.
fn tab_size(language: Option<&str>) -> TabSize {
    let (tab_size, hard_tabs) = match language {
        Some("go") => (4, true),
        Some("rust" | "python") => (4, false),
        _ => (2, false),
    };
    TabSize {
        tab_size,
        hard_tabs,
    }
}

/// A `Prose` editor has no gutter, as `DocDetail.tsx`'s `lineNumbers: false, foldGutter: false`.
pub fn code_editor(
    path: Option<&str>,
    text: &str,
    look: Look,
    window: &mut Window,
    cx: &mut App,
) -> Entity<EditorState> {
    let language = path.and_then(language_for_path);
    let text = text.to_owned();
    let gutter = look == Look::Code;
    cx.new(|cx| {
        let state = EditorState::new(window, cx)
            .line_number(gutter)
            .folding(gutter)
            .soft_wrap(true)
            .tab_size(tab_size(language))
            .default_value(text);
        match language {
            Some(language) => state.language(language),
            None => state,
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Code,
    Prose,
}

/// `state` on its parent's surface, line numbers dimmed as `codeView.ts`'s gutter.
pub fn editor(state: &Entity<EditorState>, read_only: bool, look: Look, cx: &App) -> Editor {
    let t = tokens(cx);
    let editor = Editor::new(state)
        .readonly(read_only)
        .appearance(false)
        .gutter_style(
            GutterStyle::default()
                .with_line_number_color(t.ink_dim.opacity(0.7))
                .with_active_line_number_color(t.ink_2),
        );
    match look {
        Look::Code => editor.typed(Type::Meta).tabular(),
        Look::Prose => editor.typed(Type::BodyLg),
    }
}
