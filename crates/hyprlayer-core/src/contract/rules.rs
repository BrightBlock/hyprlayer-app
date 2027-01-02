use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentRuleAction {
    Allow,
    #[default]
    Ask,
    Deny,
}

impl AgentRuleAction {
    pub const ALL: [Self; 3] = [Self::Allow, Self::Ask, Self::Deny];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    pub fn try_parse(s: &str) -> Option<Self> {
        match s {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

// WHY: tolerant deserializers keep one unknown or legacy empty value from failing the entire settings.json load.
fn deserialize_rule_action<'de, D>(
    deserializer: D,
) -> std::result::Result<AgentRuleAction, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(raw
        .as_str()
        .and_then(AgentRuleAction::try_parse)
        .unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRule {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_rule_action")]
    pub action: AgentRuleAction,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleTarget {
    Bash { prefix: Option<String>, exact: bool },
    PowerShell { prefix: Option<String>, exact: bool },
    Tool { name: String, arg: Option<String> },
}
