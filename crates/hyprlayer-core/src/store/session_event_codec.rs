use serde_json::Value;

use crate::error::{CoreError, Result};
use hyprlayer_models::session::SessionEvent;

pub use crate::contract::turns::questions_from_value;

const QUESTION_ASK: &str = "questionAsk";
const QUESTIONS: &str = "questions";

pub fn decode_raw_event(payload: &str) -> Result<SessionEvent> {
    let mut value: Value = serde_json::from_str(payload).map_err(|e| decode_error(payload, e))?;
    if is_question_ask(&value) {
        let questions = questions_from_value(value.get(QUESTIONS));
        value[QUESTIONS] = serde_json::to_value(questions).unwrap_or_else(|_| Value::Array(vec![]));
    }
    serde_json::from_value(value).map_err(|e| decode_error(payload, e))
}

// Questions stay string-encoded on disk so a rollback to a pre-typed-question build
// still reads rows this one wrote.
pub fn encode_raw_event(event: &SessionEvent) -> Result<String> {
    let mut value = serde_json::to_value(event).map_err(|e| encode_error(event, e))?;
    if is_question_ask(&value) {
        value[QUESTIONS] = Value::String(value[QUESTIONS].to_string());
    }
    serde_json::to_string(&value).map_err(|e| encode_error(event, e))
}

fn is_question_ask(value: &Value) -> bool {
    value.get("kind").and_then(Value::as_str) == Some(QUESTION_ASK)
}

fn decode_error(payload: &str, source: serde_json::Error) -> CoreError {
    CoreError::SessionEventDecode {
        detail: format!("{source} in {}", truncated(payload)),
    }
}

fn encode_error(event: &SessionEvent, source: serde_json::Error) -> CoreError {
    CoreError::SessionEventDecode {
        detail: format!("{source} while encoding a {} event", event.kind()),
    }
}

const DETAIL_CAP: usize = 200;

fn truncated(payload: &str) -> String {
    match payload.char_indices().nth(DETAIL_CAP) {
        Some((cut, _)) => format!("{}…", &payload[..cut]),
        None => payload.to_string(),
    }
}
