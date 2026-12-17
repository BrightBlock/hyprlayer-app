use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

const KEPT_PER_SESSION: usize = 32;

struct Sent {
    id: Option<String>,
    text: String,
    docs: Vec<String>,
}

#[derive(Clone, Default)]
pub(crate) struct SentDocs(Arc<Mutex<HashMap<String, VecDeque<Sent>>>>);

impl SentDocs {
    pub(crate) fn record(&self, session_id: &str, id: Option<&str>, text: &str, docs: &[String]) {
        if docs.is_empty() {
            return;
        }
        let mut sent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let queue = sent.entry(session_id.to_string()).or_default();
        queue.retain(|s| id.is_none() || s.id.as_deref() != id);
        queue.push_back(Sent {
            id: id.map(str::to_string),
            text: text.to_string(),
            docs: docs.to_vec(),
        });
        while queue.len() > KEPT_PER_SESSION {
            queue.pop_front();
        }
    }

    pub(crate) fn take(&self, session_id: &str, id: Option<&str>, text: &str) -> Vec<String> {
        let mut sent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(queue) = sent.get_mut(session_id) else {
            return Vec::new();
        };
        let at = queue.iter().position(|s| match (id, &s.id) {
            (Some(id), Some(sent)) => id == sent,
            _ => s.text == text,
        });
        let docs = at
            .and_then(|at| queue.remove(at))
            .map(|s| s.docs)
            .unwrap_or_default();
        if queue.is_empty() {
            sent.remove(session_id);
        }
        docs
    }

    pub(crate) fn forget_session(&self, session_id: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id);
    }

    pub(crate) fn holds(&self, session_id: &str, path: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session_id)
            .is_some_and(|queue| queue.iter().any(|s| s.docs.iter().any(|doc| doc == path)))
    }
}
