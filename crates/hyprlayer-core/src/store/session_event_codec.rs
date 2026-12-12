use serde_json::Value;

use crate::error::{CoreError, Result};
use hyprlayer_models::session::{Question, QuestionOption, SessionEvent};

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

pub fn questions_from_value(value: Option<&Value>) -> Vec<Question> {
    match value {
        Some(Value::Array(items)) => typed_questions(items),
        Some(Value::String(raw)) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Array(items)) => typed_questions(&items),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn typed_questions(items: &[Value]) -> Vec<Question> {
    items.iter().filter_map(question_from_value).collect()
}

fn question_from_value(value: &Value) -> Option<Question> {
    let question = str_field(value, "question")?;
    Some(Question {
        question,
        header: str_field(value, "header").unwrap_or_default(),
        multi_select: value.get("multiSelect") == Some(&Value::Bool(true)),
        options: value
            .get("options")
            .and_then(Value::as_array)
            .map(|options| options.iter().filter_map(option_from_value).collect())
            .unwrap_or_default(),
    })
}

fn option_from_value(value: &Value) -> Option<QuestionOption> {
    Some(QuestionOption {
        label: str_field(value, "label")?,
        description: str_field(value, "description").unwrap_or_default(),
    })
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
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
