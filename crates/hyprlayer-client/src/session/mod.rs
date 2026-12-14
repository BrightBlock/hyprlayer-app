//! The session transcript reducer: a pure port of the webview's `reduceEvent`, `mergeEntries` and ask handling.

pub mod replay;
pub mod sync;
mod text;
pub mod transcript;

pub use sync::{LastTurn, Merged, closed_turn_in, is_commit, merge_entries};
pub use text::NativeKind;
pub use transcript::{
    ItemKind, PendingQuestion, PermissionDecision, SessionView, TranscriptItem, add_user_message,
    cancel_pending_prompts, reduce_event, resolve_permission, resolve_question, restored_view,
    settle_unwaited_asks,
};
