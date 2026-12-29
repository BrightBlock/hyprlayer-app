use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillTarget {
    Claude,
    Agents,
}

impl SkillTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillTarget::Claude => "claude",
            SkillTarget::Agents => "agents",
        }
    }

    /// Unknown values are `None` so a newer lock's target is dropped, not fatal.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(SkillTarget::Claude),
            "agents" => Some(SkillTarget::Agents),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillScope {
    Project,
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SkillSourceKind {
    #[serde(rename = "github")]
    Github,
    #[serde(rename = "skills.sh")]
    SkillsSh,
}

impl SkillSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillSourceKind::Github => "github",
            SkillSourceKind::SkillsSh => "skills.sh",
        }
    }

    /// Unknown values are `None`: listed, never updated or restored.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "github" => Some(SkillSourceKind::Github),
            "skills.sh" => Some(SkillSourceKind::SkillsSh),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkillsShTopic {
    React,
    Nextjs,
    Design,
    Mobile,
    AgentWorkflows,
    Databases,
    Testing,
    Marketing,
}

impl SkillsShTopic {
    pub const ALL: [Self; 8] = [
        Self::React,
        Self::Nextjs,
        Self::Design,
        Self::Mobile,
        Self::AgentWorkflows,
        Self::Databases,
        Self::Testing,
        Self::Marketing,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::React => "react",
            Self::Nextjs => "nextjs",
            Self::Design => "design",
            Self::Mobile => "mobile",
            Self::AgentWorkflows => "agent-workflows",
            Self::Databases => "databases",
            Self::Testing => "testing",
            Self::Marketing => "marketing",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::React => "React",
            Self::Nextjs => "Next.js",
            Self::Design => "Design & UI",
            Self::Mobile => "Mobile",
            Self::AgentWorkflows => "Agent workflows",
            Self::Databases => "Databases",
            Self::Testing => "Testing",
            Self::Marketing => "Marketing",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s)
    }
}
