//! The doc editor (`DocDetail`, `useDocSave`): a thoughts doc's body in the shared text editor,
//! saved with its frontmatter untouched. The library page itself is G11a's.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{AnyView, App, AppContext as _, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::docs::frontmatter::FmPatch;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::runtime::library::{Document, FrontmatterEdit};
use hyprlayer_models::DocStateChange;
use hyprlayer_ui::editor::Look;
use serde_json::Value;

use crate::error::UiError;
use crate::features::files::editor::{self, Base, Source, TextEditor};
use crate::navigation::Services;
use crate::query::Fetched;
use crate::tabs::kinds::{self, TabKind, TabPlace};

pub const DOC: &str = "doc";

pub fn register(cx: &mut App) {
    kinds::register(DOC, Kind, cx);
}

/// Keyed by the id `get_doc` resolves: an indexed id or the doc's path.
struct Doc {
    id: String,
}

/// `docTitle(meta)`.
fn base(doc: Document) -> Base {
    let title = doc.meta.fm.title.clone().unwrap_or_else(|| {
        let rel = &doc.meta.rel_path;
        rel.rsplit('/').next().unwrap_or(rel).to_string()
    });
    Base {
        text: doc.body,
        mtime: doc.mtime_ms,
        id: doc.meta.id,
        label: doc.meta.rel_path,
        title: Some(title),
    }
}

impl Source for Doc {
    fn path(&self) -> &str {
        &self.id
    }

    fn read(&self, client: Arc<RpcClient>) -> Fetched<Base> {
        let id = self.id.clone();
        Box::pin(async move { Ok(base(client.get_doc(id).await.map_err(UiError::from)?)) })
    }

    /// Then re-reads for the mtime and body the server wrote, unless another write beat the read.
    fn write(&self, client: Arc<RpcClient>, text: String, sent: Base) -> Fetched<Base> {
        let id = self.id.clone();
        Box::pin(async move {
            let frontmatter = FrontmatterEdit::Patch(FmPatch::default());
            let saved = client
                .save_doc_parts(id.clone(), text.clone(), frontmatter, sent.mtime)
                .await
                .map_err(UiError::from)?;
            let ours = Base {
                text,
                mtime: saved.mtime_ms,
                ..sent
            };
            Ok(match client.get_doc(id).await {
                Ok(fresh) if (fresh.mtime_ms - saved.mtime_ms).abs() < 0.5 => base(fresh),
                _ => ours,
            })
        })
    }

    fn conflict(&self) -> &'static str {
        "doc_conflict"
    }

    fn changed_by(&self, event: &RuntimeEvent, base: &Base) -> bool {
        match event {
            RuntimeEvent::ThoughtsIndexUpdated { ids, .. } => {
                ids.is_empty() || ids.contains(&base.id)
            }
            // A read toggle leaves the bytes alone.
            RuntimeEvent::DocStateChanged {
                ids,
                change: DocStateChange::Agent,
            } => ids.contains(&base.id),
            _ => false,
        }
    }

    fn preview<'a>(&self, text: &'a str) -> Option<&'a str> {
        Some(text)
    }

    fn look(&self) -> Look {
        Look::Prose
    }
}

struct Kind;

impl TabKind for Kind {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let services = cx.global::<Services>().clone();
        let source = Rc::new(Doc {
            id: place.spec.key.clone().unwrap_or_default(),
        });
        let place = place.clone();
        cx.new(|cx| TextEditor::new(source, services, place, window, cx))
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
