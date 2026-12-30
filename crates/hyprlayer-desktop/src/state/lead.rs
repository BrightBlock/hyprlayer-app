//! What the Lead dock keeps per host: which projects' docks are expanded (this launch only), and
//! the Lead panel's width beside the expanded dock's chat.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub const WIDTH_MIN: f32 = 240.0;
pub const WIDTH_MAX: f32 = 560.0;
/// The chat keeps at least this much of the split.
const KEEP: f32 = 360.0;
const WIDTH_DEFAULT: f32 = 300.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    /// Not kept across launches: an expanded dock covers the board, so each launch opens on it.
    #[serde(skip)]
    pub expanded: BTreeSet<String>,
    #[serde(skip)]
    pub emptied: BTreeSet<String>,
    pub width: f32,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub collapsed_sections: BTreeSet<String>,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            expanded: BTreeSet::new(),
            emptied: BTreeSet::new(),
            width: WIDTH_DEFAULT,
            collapsed_sections: BTreeSet::new(),
        }
    }
}

/// `maxBeside`: the widest the panel may be in a split `row` wide; an unmeasured row leaves the cap.
pub fn max_beside(row: f32) -> f32 {
    if row <= 0.0 {
        WIDTH_MAX
    } else {
        (row - KEEP).clamp(WIDTH_MIN, WIDTH_MAX)
    }
}

impl Dock {
    pub fn width_in(&self, row: f32) -> f32 {
        self.width.clamp(WIDTH_MIN, max_beside(row))
    }

    pub fn set_expanded(&mut self, project: &str, expanded: bool) {
        if expanded {
            self.expanded.insert(project.to_string());
        } else {
            self.expanded.remove(project);
        }
    }

    pub fn set_emptied(&mut self, project: &str, emptied: bool) -> bool {
        match emptied {
            true => self.emptied.insert(project.to_string()),
            false => self.emptied.remove(project),
        }
    }

    pub fn is_collapsed(&self, section: &str) -> bool {
        self.collapsed_sections.contains(section)
    }

    pub fn toggle_section(&mut self, section: &str) {
        if !self.collapsed_sections.remove(section) {
            self.collapsed_sections.insert(section.to_string());
        }
    }
}
