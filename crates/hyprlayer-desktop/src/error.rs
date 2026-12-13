//! What the UI shows for a failed call: the wire envelope's message and remedy (`errorMessage`/`errorRemedy` in the webview).

use gpui::{AnyElement, App, ClickEvent, Div, IntoElement as _, SharedString, Stateful, Window};
use hyprlayer_client::error::AppError;
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::{Click, OnClick};
use hyprlayer_ui::note;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiError {
    pub code: String,
    pub message: String,
    pub remedy: Option<String>,
}

impl UiError {
    pub fn disconnected() -> Self {
        Self {
            code: "server_disconnected".into(),
            message: "Not connected to the Hyprlayer server.".into(),
            remedy: None,
        }
    }

    /// A failure the UI found itself, with no code from the server and no remedy.
    pub fn local(message: impl Into<String>) -> Self {
        Self {
            code: "local".into(),
            message: message.into(),
            remedy: None,
        }
    }

    pub fn cancelled() -> Self {
        Self {
            code: "cancelled".into(),
            message: "The call was cancelled.".into(),
            remedy: None,
        }
    }
}

impl UiError {
    /// The message and its remedy as one line, for a surface with room for only one.
    pub fn line(&self) -> String {
        match &self.remedy {
            Some(remedy) => format!("{} {remedy}", self.message),
            None => self.message.clone(),
        }
    }
}

impl From<AppError> for UiError {
    fn from(e: AppError) -> Self {
        Self {
            code: e.code,
            message: e.message,
            remedy: e.remedy,
        }
    }
}

impl From<WireError> for UiError {
    fn from(e: WireError) -> Self {
        Self {
            code: e.code,
            message: e.message,
            remedy: e.remedy,
        }
    }
}

/// `ErrorNote` with whitespace collapsed and an optional `<id>:dismiss` close button.
pub fn error_note(id: &str, error: &UiError, dismiss: Option<Click>, cx: &App) -> Div {
    let close = dismiss.map(|d| dismiss_error(format!("{id}:dismiss").into(), d, cx));
    note::tracked_error(
        id.to_string(),
        note::collapsed(&error.message),
        error.remedy.as_deref().map(note::collapsed),
        close,
        cx,
    )
}

/// `error_note` around a caller-built Dismiss button (e.g. for custom dialog Tab order).
pub fn error_note_with(id: &str, error: &UiError, dismiss: Stateful<Div>, cx: &App) -> Div {
    note::tracked_error(
        id.to_string(),
        note::collapsed(&error.message),
        error.remedy.as_deref().map(note::collapsed),
        Some(dismiss),
        cx,
    )
}

/// Corner close button for a bad note.
pub fn dismiss_error(id: SharedString, dismiss: Click, cx: &App) -> Stateful<Div> {
    note::dismiss_error(id, move |_, window, cx| dismiss(window, cx), cx)
}

/// `ErrorNote` tracked at `id`; when dismissible, tracks its close button at `<id>-dismiss`.
pub fn error_note_raw(
    id: impl Into<SharedString>,
    error: &UiError,
    dismiss: Option<OnClick>,
    cx: &App,
) -> AnyElement {
    let id: SharedString = id.into();
    let close = dismiss.map(|on_click| {
        note::dismiss_error(SharedString::from(format!("{id}-dismiss")), on_click, cx)
    });
    note::tracked_error(id, error.message.clone(), error.remedy.clone(), close, cx)
        .into_any_element()
}

/// Inline error banner under a tab header, tracked at `id` with close at `<id>-dismiss`.
pub fn error_banner(
    id: &'static str,
    error: &UiError,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    note::inline_error(id, &error.message, error.remedy.as_deref(), on_dismiss, cx)
}
