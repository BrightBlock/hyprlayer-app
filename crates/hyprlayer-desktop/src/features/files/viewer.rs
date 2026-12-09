//! The `file` tab: a worktree file in the text editor, keyed by its worktree-relative path.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{AnyView, App, AppContext as _, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::docs::parts;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::runtime::library::FrontmatterEdit;
use hyprlayer_ui::editor::Look;
use serde_json::Value;

use super::editor::{self, Base, Source, TextEditor};
use crate::error::UiError;
use crate::navigation::ShellServices;
use crate::query::Fetched;
use crate::tabs::kinds::{TabKind, TabPlace};

struct WorktreeFile {
    workstream: String,
    path: String,
}

fn markdown(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    [".md", ".markdown", ".mdx"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

impl Source for WorktreeFile {
    fn path(&self) -> &str {
        &self.path
    }

    fn read(&self, client: Arc<RpcClient>) -> Fetched<Base> {
        let (ws, path) = (self.workstream.clone(), self.path.clone());
        Box::pin(async move {
            let file = client
                .worktree_read_file(ws.clone(), path.clone())
                .await
                .map_err(UiError::from)?;
            Ok(Base {
                text: file.content,
                mtime: file.mtime_ms,
                id: format!("{ws}:{path}"),
                label: path,
                title: None,
                head: None,
            })
        })
    }

    fn write(
        &self,
        client: Arc<RpcClient>,
        text: String,
        _: Option<FrontmatterEdit>,
        base: Base,
    ) -> Fetched<Base> {
        let (ws, path) = (self.workstream.clone(), self.path.clone());
        Box::pin(async move {
            let mtime = client
                .worktree_write_file(ws, path, text.clone(), base.mtime)
                .await
                .map_err(UiError::from)?;
            Ok(Base {
                text,
                mtime,
                ..base
            })
        })
    }

    fn conflict(&self) -> &'static str {
        "file_conflict"
    }

    fn changed_by(&self, event: &RuntimeEvent, _: &Base) -> bool {
        matches!(event, RuntimeEvent::WorktreeChanged { workstream_id } if *workstream_id == self.workstream)
    }

    /// `splitFrontmatter(content).body`.
    fn preview<'a>(&self, text: &'a str) -> Option<&'a str> {
        markdown(&self.path).then(|| parts::split(text).body(text))
    }

    fn look(&self) -> Look {
        Look::Code
    }
}

pub struct Kind;

impl TabKind for Kind {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let services = cx.global::<ShellServices>().clone();
        let source = Rc::new(WorktreeFile {
            workstream: place.workstream.clone(),
            path: place.spec.key.clone().unwrap_or_default(),
        });
        let place = place.clone();
        cx.new(|cx| TextEditor::new(source, services, Some(place), window, cx))
            .into()
    }

    fn close(&self, _: &TabPlace, view: Option<&AnyView>, _: bool, cx: &mut App) {
        if let Some(view) = view {
            editor::stash(view, cx);
        }
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        editor::dump(view, cx)
    }
}
