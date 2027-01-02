use std::collections::HashSet;

use hyprlayer_models::session::{PriorTurns, Question, QuestionOption};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStop {
    pub seq: i64,
    pub client_message_id: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Rewinds {
    pub any: bool,
    pub kept: PriorTurns,
    pub removed: HashSet<String>,
    pub owed: Vec<PriorTurns>,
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
