use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectSource {
    Clone,
    Disk,
    Folder,
}

impl ProjectSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ProjectSource::Clone => "clone",
            ProjectSource::Disk => "disk",
            ProjectSource::Folder => "folder",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "clone" => ProjectSource::Clone,
            "folder" => ProjectSource::Folder,
            _ => ProjectSource::Disk,
        }
    }

    pub fn is_git(self) -> bool {
        self != ProjectSource::Folder
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRecord {
    pub path: String,
    pub name: String,
    pub origin_url: Option<String>,
    pub source: ProjectSource,
    pub created_at: f64,
    #[serde(default)]
    pub icon: ProjectIcon,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectIcon {
    #[default]
    Owner,
    Letters {
        color: TileColor,
    },
    Glyph {
        glyph: ProjectGlyph,
    },
    Image {
        image: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TileColor {
    Slate,
    Red,
    Orange,
    Amber,
    Green,
    Teal,
    Blue,
    Violet,
}

impl TileColor {
    pub const ALL: [TileColor; 8] = [
        TileColor::Slate,
        TileColor::Red,
        TileColor::Orange,
        TileColor::Amber,
        TileColor::Green,
        TileColor::Teal,
        TileColor::Blue,
        TileColor::Violet,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TileColor::Slate => "slate",
            TileColor::Red => "red",
            TileColor::Orange => "orange",
            TileColor::Amber => "amber",
            TileColor::Green => "green",
            TileColor::Teal => "teal",
            TileColor::Blue => "blue",
            TileColor::Violet => "violet",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectGlyph {
    Code,
    Terminal,
    Globe,
    Library,
    Server,
    Device,
    Layers,
    Star,
    Goal,
    Ship,
    Skill,
    Workshop,
    Research,
    Plugin,
    Hash,
    Braces,
}

impl ProjectGlyph {
    pub const ALL: [ProjectGlyph; 16] = [
        ProjectGlyph::Code,
        ProjectGlyph::Terminal,
        ProjectGlyph::Globe,
        ProjectGlyph::Library,
        ProjectGlyph::Server,
        ProjectGlyph::Device,
        ProjectGlyph::Layers,
        ProjectGlyph::Star,
        ProjectGlyph::Goal,
        ProjectGlyph::Ship,
        ProjectGlyph::Skill,
        ProjectGlyph::Workshop,
        ProjectGlyph::Research,
        ProjectGlyph::Plugin,
        ProjectGlyph::Hash,
        ProjectGlyph::Braces,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ProjectGlyph::Code => "code",
            ProjectGlyph::Terminal => "terminal",
            ProjectGlyph::Globe => "globe",
            ProjectGlyph::Library => "library",
            ProjectGlyph::Server => "server",
            ProjectGlyph::Device => "device",
            ProjectGlyph::Layers => "layers",
            ProjectGlyph::Star => "star",
            ProjectGlyph::Goal => "goal",
            ProjectGlyph::Ship => "ship",
            ProjectGlyph::Skill => "skill",
            ProjectGlyph::Workshop => "workshop",
            ProjectGlyph::Research => "research",
            ProjectGlyph::Plugin => "plugin",
            ProjectGlyph::Hash => "hash",
            ProjectGlyph::Braces => "braces",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CreateStep {
    Folder,
    Repository,
    Commit,
    GithubRepo,
    Push,
    Thoughts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepStatus {
    Running,
    Done,
    Failed,
    Skipped,
}
