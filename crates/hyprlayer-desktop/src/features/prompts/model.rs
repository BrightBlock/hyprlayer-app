//! `prompts.ts`, `promptsIo.ts` and `promptVars.ts`: the library's rules, with no GPUI in them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use hyprlayer_client::error::AppError;
use hyprlayer_core::error::CoreError;
use hyprlayer_core::pipeline::{COMMIT_PROMPT_DEFAULT, SHIP_PROMPT_TEMPLATE};
use hyprlayer_core::runtime::prompts::{
    normalize_chord, PromptConflictAction, PromptConflictKind, PromptExportEntry,
    PromptExportRequest, PromptExportSelection, PromptImportCandidate, PromptImportPreview,
    MAX_PROMPTS_FILE_BYTES, PROMPTS_FILE_EXT,
};
use hyprlayer_core::settings::{AppSettings, CustomPrompt, PromptSettings};
use hyprlayer_models::{WorkstreamStatus, WorktreeMode};
use hyprlayer_server::rpc::{PromptContext, WorkstreamView};
use regex::Regex;

use crate::error::UiError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinId {
    Commit,
    Ship,
}

impl BuiltinId {
    pub fn key(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Ship => "ship",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        BUILTIN_PROMPTS
            .iter()
            .map(|b| b.id)
            .find(|b| b.key() == key)
    }

    pub fn def(self) -> &'static BuiltinPrompt {
        match self {
            Self::Commit => &BUILTIN_PROMPTS[0],
            Self::Ship => &BUILTIN_PROMPTS[1],
        }
    }

    /// Tauri's `PromptDefaults`.
    pub fn stock(self) -> &'static str {
        match self {
            Self::Commit => COMMIT_PROMPT_DEFAULT,
            Self::Ship => SHIP_PROMPT_TEMPLATE,
        }
    }
}

pub struct BuiltinPrompt {
    pub id: BuiltinId,
    pub name: &'static str,
    pub command_id: &'static str,
    pub description: &'static str,
}

pub const BUILTIN_PROMPTS: [BuiltinPrompt; 2] = [
    BuiltinPrompt {
        id: BuiltinId::Commit,
        name: "Commit",
        command_id: "ws.commit",
        description: "Checkpoint this worktree's changes locally. No push or PR.",
    },
    BuiltinPrompt {
        id: BuiltinId::Ship,
        name: "Ship",
        command_id: "ws.ship",
        description: "Commit, push, and open a pull request against the base branch.",
    },
];

pub struct PromptVar {
    pub token: &'static str,
    pub desc: &'static str,
    value: fn(&PromptContext) -> &str,
}

pub const PROMPT_VARS: [PromptVar; 5] = [
    PromptVar {
        token: "{{branch}}",
        desc: "Current worktree branch",
        value: |c| &c.branch,
    },
    PromptVar {
        token: "{{base_branch}}",
        desc: "PR target branch",
        value: |c| &c.base_branch,
    },
    PromptVar {
        token: "{{changed_files}}",
        desc: "Working-tree change summary",
        value: |c| &c.changed_files,
    },
    PromptVar {
        token: "{{diff}}",
        desc: "Working-tree diff vs HEAD (truncated)",
        value: |c| &c.diff,
    },
    PromptVar {
        token: "{{last_commit}}",
        desc: "Most recent commit subject",
        value: |c| &c.last_commit,
    },
];

pub const PROMPT_INPUT_TOKEN: &str = "{{input}}";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Pinned,
    Overrides,
}

impl Filter {
    pub const ALL: [Filter; 3] = [Self::All, Self::Pinned, Self::Overrides];

    pub fn key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Pinned => "pinned",
            Self::Overrides => "overrides",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All prompts",
            Self::Pinned => "Pinned to composer",
            Self::Overrides => "Project overrides",
        }
    }

    pub fn keeps(self, p: &CustomPrompt) -> bool {
        match self {
            Self::All => true,
            Self::Pinned => p.pinned,
            Self::Overrides => !p.overrides.is_empty(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptInput {
    pub token: String,
    pub label: String,
}

impl PromptInput {
    pub fn shown_label(&self) -> &str {
        if self.label.is_empty() {
            "argument"
        } else {
            &self.label
        }
    }
}

static INPUT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{input(?::([^}]*))?\}\}").expect("a valid input pattern"));

pub fn body_has_vars(body: &str) -> bool {
    PROMPT_VARS.iter().any(|v| body.contains(v.token))
}

/// Each `{{input}}`/`{{input:label}}` once, in first-use order.
pub fn prompt_inputs(body: &str) -> Vec<PromptInput> {
    let mut seen = HashSet::new();
    INPUT_RE
        .captures_iter(body)
        .filter_map(|m| {
            let token = m[0].to_string();
            seen.insert(token.clone()).then(|| PromptInput {
                token,
                label: m.get(1).map_or("", |l| l.as_str()).trim().to_string(),
            })
        })
        .collect()
}

/// Replaces in one left-to-right pass, so a value is never itself rescanned for tokens.
fn substitute(body: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let mut next: Option<(usize, &str, &str)> = None;
        for &(token, value) in pairs {
            if let Some(i) = rest.find(token) {
                if next.is_none_or(|(at, _, _)| i < at) {
                    next = Some((i, token, value));
                }
            }
        }
        let Some((i, token, value)) = next else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..i]);
        out.push_str(value);
        rest = &rest[i + token.len()..];
    }
}

pub fn resolve_body(
    body: &str,
    ctx: Option<&PromptContext>,
    args: &HashMap<String, String>,
) -> String {
    let inputs = prompt_inputs(body);
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if let Some(ctx) = ctx {
        pairs.extend(PROMPT_VARS.iter().map(|v| (v.token, (v.value)(ctx))));
    }
    pairs.extend(inputs.iter().map(|i| {
        (
            i.token.as_str(),
            args.get(&i.token).map_or("", String::as_str),
        )
    }));
    substitute(body, &pairs)
}

pub fn effective_custom_body<'a>(prompt: &'a CustomPrompt, project: Option<&str>) -> &'a str {
    project
        .and_then(|p| prompt.overrides.get(p))
        .unwrap_or(&prompt.body)
}

pub fn is_runnable(prompt: &CustomPrompt, project: Option<&str>) -> bool {
    !effective_custom_body(prompt, project).trim().is_empty()
}

pub fn effective_builtin_body(settings: &AppSettings, id: BuiltinId) -> &str {
    settings
        .prompts
        .builtin_bodies
        .get(id.key())
        .map_or(id.stock(), String::as_str)
}

pub fn is_builtin_modified(settings: &AppSettings, id: BuiltinId) -> bool {
    settings
        .prompts
        .builtin_bodies
        .get(id.key())
        .is_some_and(|b| b != id.stock())
}

/// `sanitizedForSave`: a blank built-in body means the stock one.
pub fn sanitize(prompts: &mut PromptSettings) {
    prompts.builtin_bodies.retain(|_, b| !b.trim().is_empty());
}

pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

pub fn first_line(body: &str) -> &str {
    body.split('\n').next().unwrap_or_default()
}

pub fn preview_args(body: &str) -> HashMap<String, String> {
    prompt_inputs(body)
        .into_iter()
        .map(|i| {
            let shown = format!("‹{}›", i.shown_label());
            (i.token, shown)
        })
        .collect()
}

pub fn used_vars(body: &str) -> Vec<&'static PromptVar> {
    PROMPT_VARS
        .iter()
        .filter(|v| body.contains(v.token))
        .collect()
}

/// Live, non-folder workstreams, newest first.
pub fn preview_candidates(views: &[WorkstreamView]) -> Vec<&WorkstreamView> {
    let mut out: Vec<&WorkstreamView> = views
        .iter()
        .filter(|v| {
            v.item.status != WorkstreamStatus::Archived
                && v.item.worktree_mode != WorktreeMode::Folder
        })
        .collect();
    out.sort_by(|a, b| b.item.updated_at.total_cmp(&a.item.updated_at));
    out
}

pub fn default_preview_target<'a>(
    candidates: &[&'a WorkstreamView],
    scope_project: Option<&str>,
) -> Option<&'a WorkstreamView> {
    scope_project
        .and_then(|p| candidates.iter().find(|v| v.item.project_path == p))
        .or(candidates.first())
        .copied()
}

pub fn plural(n: u64, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

pub fn worktree_status_line(view: &WorkstreamView) -> String {
    let git = &view.git;
    let base = view.item.base_branch.trim_start_matches("origin/");
    let line = format!(
        "{} changed · {} ahead of {base}",
        plural(u64::from(git.dirty + git.untracked), "file"),
        plural(u64::from(git.base.ahead), "commit"),
    );
    match git.upstream.as_ref().map_or(0, |u| u.behind) {
        0 => line,
        behind => format!("{line} · {behind} behind upstream"),
    }
}

const TITLE_ARG_MAX: usize = 40;

/// `runTitle`: the prompt's name, and the first answer when there is one.
pub fn run_title(name: &str, detail: &str) -> String {
    if detail.is_empty() {
        return name.to_string();
    }
    let short = if detail.chars().count() > TITLE_ARG_MAX {
        let head: String = detail.chars().take(TITLE_ARG_MAX - 1).collect();
        format!("{head}…")
    } else {
        detail.to_string()
    };
    format!("{name}: {short}")
}

/// A custom prompt about to run: its text for the workstream's project and what it asks.
#[derive(Clone, Debug)]
pub struct RunPlan {
    pub name: String,
    pub body: String,
    pub inputs: Vec<PromptInput>,
    /// Text typed after `/slug` (G7's composer); empty from the palette and chords.
    pub typed: String,
}

impl RunPlan {
    pub fn new(prompt: &CustomPrompt, project: Option<&str>, typed: &str) -> Self {
        let body = effective_custom_body(prompt, project).to_string();
        let name = if prompt.name.is_empty() {
            "Prompt".to_string()
        } else {
            prompt.name.clone()
        };
        Self {
            name,
            inputs: prompt_inputs(&body),
            body,
            typed: typed.to_string(),
        }
    }

    /// The typed text fills the first input.
    pub fn seed(&self) -> HashMap<String, String> {
        match self.inputs.first() {
            Some(first) if !self.typed.is_empty() => {
                HashMap::from([(first.token.clone(), self.typed.clone())])
            }
            _ => HashMap::new(),
        }
    }

    pub fn asks(&self) -> bool {
        self.inputs.len() > 1 || (self.inputs.len() == 1 && self.typed.is_empty())
    }

    pub fn needs_context(&self) -> bool {
        body_has_vars(&self.body)
    }

    /// The text to send and the session title.
    pub fn resolve(
        &self,
        ctx: Option<&PromptContext>,
        args: &HashMap<String, String>,
    ) -> (String, String) {
        let resolved = resolve_body(&self.body, ctx, args);
        let text = if self.inputs.is_empty() && !self.typed.is_empty() {
            format!("{resolved}\n\n{}", self.typed)
        } else {
            resolved
        };
        let detail = self
            .inputs
            .iter()
            .filter_map(|i| args.get(&i.token).map(|v| v.trim()))
            .find(|v| !v.is_empty())
            .unwrap_or(self.typed.as_str());
        (text, run_title(&self.name, detail))
    }
}

pub fn default_export_name() -> String {
    format!("hyprlayer-prompts.{PROMPTS_FILE_EXT}")
}

pub fn export_file_name(name: &str) -> String {
    let s = slug(name);
    let s = if s.is_empty() { "prompt".into() } else { s };
    format!("{s}.{PROMPTS_FILE_EXT}")
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExportEntry {
    /// A built-in's key or a custom prompt's id.
    pub id: String,
    pub name: String,
    pub builtin: Option<BuiltinId>,
    pub body: String,
    pub chord: Option<String>,
    pub overrides: BTreeMap<String, String>,
}

/// Built-ins first, with their effective chords, then the custom prompts.
pub fn export_entries(
    settings: &AppSettings,
    chord_of: impl Fn(&str) -> Option<String>,
) -> Vec<ExportEntry> {
    let builtins = BUILTIN_PROMPTS.iter().map(|b| ExportEntry {
        id: b.id.key().into(),
        name: b.name.into(),
        builtin: Some(b.id),
        body: effective_builtin_body(settings, b.id).into(),
        chord: chord_of(b.command_id),
        overrides: BTreeMap::new(),
    });
    let custom = settings.prompts.custom.iter().map(|c| ExportEntry {
        id: c.id.clone(),
        name: c.name.clone(),
        builtin: None,
        body: c.body.clone(),
        chord: c.chord.as_deref().map(normalize_chord),
        overrides: c
            .overrides
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    });
    builtins.chain(custom).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    pub include_chords: bool,
    pub include_overrides: bool,
}

pub fn export_request(entries: &[ExportEntry], opts: ExportOptions) -> PromptExportRequest {
    PromptExportRequest {
        selection: PromptExportSelection {
            entries: entries
                .iter()
                .map(|e| PromptExportEntry {
                    name: e.name.clone(),
                    body: e.body.clone(),
                    chord: e.chord.clone(),
                    overrides: e.overrides.clone(),
                })
                .collect(),
            include_chords: opts.include_chords,
            include_overrides: opts.include_overrides,
            source: None,
        },
    }
}

#[derive(Clone, Debug)]
pub struct ImportRow {
    pub candidate: PromptImportCandidate,
    pub conflict: Option<PromptConflictKind>,
}

pub fn import_rows(preview: &PromptImportPreview) -> Vec<ImportRow> {
    let kinds: HashMap<&str, PromptConflictKind> = preview
        .conflicts
        .iter()
        .map(|c| (c.key.as_str(), c.kind))
        .collect();
    preview
        .prompts
        .iter()
        .map(|p| ImportRow {
            conflict: kinds.get(p.key.as_str()).copied(),
            candidate: p.clone(),
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportDecision {
    pub include: bool,
    pub resolution: PromptConflictAction,
}

impl Default for ImportDecision {
    fn default() -> Self {
        Self {
            include: true,
            resolution: PromptConflictAction::KeepBoth,
        }
    }
}

pub fn conflict_actions(
    rows: &[ImportRow],
    decisions: &HashMap<String, ImportDecision>,
) -> BTreeMap<String, PromptConflictAction> {
    rows.iter()
        .map(|row| {
            let d = decisions
                .get(&row.candidate.key)
                .copied()
                .unwrap_or_default();
            let action = match (d.include, row.conflict) {
                (false, _) => PromptConflictAction::Skip,
                (true, Some(_)) => d.resolution,
                (true, None) => PromptConflictAction::KeepBoth,
            };
            (row.candidate.key.clone(), action)
        })
        .collect()
}

pub fn will_import_count(rows: &[ImportRow], decisions: &HashMap<String, ImportDecision>) -> usize {
    conflict_actions(rows, decisions)
        .values()
        .filter(|a| **a != PromptConflictAction::Skip)
        .count()
}

/// `rowNotes`: why an imported row may land differently than it reads.
pub fn import_notes(
    row: &ImportRow,
    resolution: PromptConflictAction,
    chord_label: impl Fn(&str) -> String,
) -> Vec<String> {
    let c = &row.candidate;
    let mut notes = Vec::new();
    let chord_shown = row.conflict.is_none() || resolution != PromptConflictAction::Replace;
    if let (true, Some(chord), true) = (c.chord_taken, c.chord.as_deref(), chord_shown) {
        notes.push(format!(
            "{} is already assigned in your library. This copy imports without a shortcut.",
            chord_label(chord)
        ));
    }
    if !c.unknown_projects.is_empty() {
        notes.push(format!(
            "Includes a project override for “{}”. No matching project here, so it will be dropped.",
            c.unknown_projects.join("”, “")
        ));
    }
    notes
}

fn too_large() -> UiError {
    AppError::from(CoreError::PromptsFileTooLarge).into()
}

/// `write_prompt_export`'s rule: keep `.hlprompts`, add it when there is no extension, refuse
/// any other.
pub fn export_path(path: &Path) -> Result<PathBuf, UiError> {
    let ext = format!(".{PROMPTS_FILE_EXT}");
    if path.to_string_lossy().ends_with(&ext) {
        return Ok(path.to_path_buf());
    }
    if path.extension().is_some() {
        return Err(AppError::from(CoreError::PromptsFileInvalid {
            detail: format!("Prompt exports must use the .{PROMPTS_FILE_EXT} extension."),
        })
        .into());
    }
    let mut out = path.as_os_str().to_owned();
    out.push(&ext);
    Ok(PathBuf::from(out))
}

/// Blocking: call it off the foreground.
pub fn write_export(path: &Path, contents: &str) -> Result<PathBuf, UiError> {
    if contents.len() as u64 > MAX_PROMPTS_FILE_BYTES {
        return Err(too_large());
    }
    let path = export_path(path)?;
    std::fs::write(&path, contents.as_bytes())
        .map_err(|e| AppError::internal(format!("write {}: {e}", path.display())))?;
    Ok(path)
}

/// Blocking: call it off the foreground.
pub fn read_import(path: &Path) -> Result<String, UiError> {
    let unreadable = |e: std::io::Error| {
        UiError::from(AppError::internal(format!("read {}: {e}", path.display())))
    };
    if std::fs::metadata(path).map_err(unreadable)?.len() > MAX_PROMPTS_FILE_BYTES {
        return Err(too_large());
    }
    std::fs::read_to_string(path).map_err(unreadable)
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}
