use std::borrow::Cow;

use hyprlayer_models::goal::{
    GoalCheck, GoalCheckKind, GoalCheckOutcome, GoalCheckResult, GoalSource, GoalSpec,
};

use crate::agent::Harness;
use crate::claude::PermissionMode;

pub use hyprlayer_models::agent::Stage;

pub fn pipeline_rank(stage: Stage) -> Option<u8> {
    match stage {
        Stage::Research => Some(0),
        Stage::Plan => Some(1),
        Stage::Implement => Some(2),
        Stage::Validate => Some(3),
        Stage::Commit => Some(4),
        Stage::Ship => Some(5),
        Stage::Revise => Some(6),
        Stage::General => None,
    }
}

pub struct StagePolicy {
    pub permission_mode: PermissionMode,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
}

const READ_ONLY: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "Task",
    "Agent",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
    "Bash(git log:*)",
    "Bash(git diff:*)",
    "Bash(git show:*)",
    "Bash(git status:*)",
    "Bash(git blame:*)",
    "Bash(rg:*)",
    "Bash(hyprlayer:*)",
];

fn allow(extra: &[&str]) -> Vec<String> {
    READ_ONLY
        .iter()
        .chain(extra.iter())
        .map(|s| s.to_string())
        .collect()
}

fn deny(specs: &[&str]) -> Vec<String> {
    specs.iter().map(|s| s.to_string()).collect()
}

/// Validate may edit thoughts docs (its plan's `status`), never the worktree.
pub fn thoughts_edit_rules(stage: Stage, thoughts_roots: &[std::path::PathBuf]) -> Vec<String> {
    if stage != Stage::Validate {
        return Vec::new();
    }
    // Claude's permission rules mark an absolute path with a leading `//`.
    thoughts_roots
        .iter()
        .map(|root| {
            format!(
                "Edit(//{}/**)",
                root.display().to_string().trim_start_matches('/')
            )
        })
        .collect()
}

/// Whether `child` pre-approves nothing `parent` does not, counting Validate's thoughts edits.
pub fn pre_approves_within(child: Stage, parent: Stage) -> bool {
    let parent_tools = policy_for(parent).allowed_tools;
    let thoughts_edits_covered = child != Stage::Validate
        || parent == Stage::Validate
        || parent_tools.iter().any(|t| t == "Edit");
    thoughts_edits_covered
        && policy_for(child)
            .allowed_tools
            .iter()
            .all(|t| parent_tools.contains(t))
}

/// A goal's validate run only reports; promoting the plan stays with the person.
pub const REPORT_ONLY_DENY: [&str; 4] = [
    "Edit",
    "Write",
    "NotebookEdit",
    "Bash(hyprlayer thoughts sync:*)",
];

pub fn policy_for(stage: Stage) -> StagePolicy {
    match stage {
        Stage::General => StagePolicy {
            permission_mode: PermissionMode::Default,
            allowed_tools: allow(&[]),
            disallowed_tools: deny(&[]),
        },
        Stage::Research => StagePolicy {
            permission_mode: PermissionMode::Default,
            allowed_tools: allow(&["Write", "Edit"]),
            disallowed_tools: deny(&["Bash(git push:*)"]),
        },
        // The plan skill has its own approval gate; Claude's plan mode would move the plan out of thoughts.
        Stage::Plan => StagePolicy {
            permission_mode: PermissionMode::AcceptEdits,
            allowed_tools: allow(&["Write", "Edit"]),
            disallowed_tools: deny(&["Bash(git push:*)", "EnterPlanMode"]),
        },
        Stage::Implement => StagePolicy {
            permission_mode: PermissionMode::AcceptEdits,
            allowed_tools: allow(&["Write", "Edit", "Bash(git add:*)", "Bash(git commit:*)"]),
            disallowed_tools: deny(&["Bash(git push:*)"]),
        },
        // Edit stays off the deny list so `thoughts_edit_rules` can grant the plan's status promotion.
        Stage::Validate => StagePolicy {
            permission_mode: PermissionMode::Default,
            allowed_tools: allow(&[]),
            disallowed_tools: deny(&["Write", "Bash(git commit:*)"]),
        },
        Stage::Commit => StagePolicy {
            permission_mode: PermissionMode::Default,
            allowed_tools: allow(&["Bash(git add:*)", "Bash(git commit:*)"]),
            disallowed_tools: deny(&["Bash(gh:*)"]),
        },
        Stage::Ship => StagePolicy {
            permission_mode: PermissionMode::Default,
            allowed_tools: allow(&SHIP_TOOLS),
            disallowed_tools: deny(&["Skill"]),
        },
        Stage::Revise => StagePolicy {
            permission_mode: PermissionMode::Default,
            allowed_tools: allow(&SHIP_TOOLS),
            disallowed_tools: deny(&[]),
        },
    }
}

const SHIP_TOOLS: [&str; 7] = [
    "Write",
    "Edit",
    "Bash(git add:*)",
    "Bash(git commit:*)",
    "Bash(git push:*)",
    "Bash(gh pr:*)",
    "Bash(gh:*)",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAgent {
    pub name: &'static str,
    pub description: &'static str,
    pub prompt: Cow<'static, str>,
    pub disallowed_tools: &'static [&'static str],
    pub hooks: Option<serde_json::Value>,
}

pub const SHIP_AGENT: SessionAgent = SessionAgent {
    name: "hyprlayer-ship",
    description: "Commits, pushes, and opens the pull request for one workstream branch.",
    prompt: Cow::Borrowed(
        "You publish one branch: commit the worktree, push it, open the pull request, \
then write its description. Nothing else. Do not review, refactor, or fix code on the way \
through, and do not improvise a PR body when a later step will write it.\n\n\
The two skills you need (`/commit`, `/describe_pr`) are handed to you as slash commands \
already expanded into the conversation. You cannot invoke skills yourself and never need to.",
    ),
    disallowed_tools: &[],
    hooks: None,
};

pub fn agent_for(stage: Stage) -> Option<SessionAgent> {
    match stage {
        Stage::Ship => Some(SHIP_AGENT),
        _ => None,
    }
}

pub const SHIP_PROMPT_TEMPLATE: &str = "/commit\n\nOnce the commit lands, push the branch to \
its remote. Only after the commit and push succeed, open a pull request against \
`{{base_branch}}` with a clear title. Leave the body as a short placeholder, since the description \
is written for you in a follow-up step, so do not improvise one.";

pub const SHIP_DESCRIBE_PROMPT: &str = "/describe_pr";

pub const COMMIT_PROMPT_DEFAULT: &str = "/commit\n\nAfter the commit lands, use the \
AskUserQuestion tool to ask whether to also push the branch and its new commits to the \
remote, and push only if the user confirms. Never open a pull request from here. That's \
Ship.";

pub const COMMIT_PROMPT_NO_ASK_TOOL: &str = "/commit\n\nAfter the commit lands, ask whether to \
also push the branch and its new commits to the remote, and push only if the user confirms. \
Never open a pull request from here. That's Ship.";

pub const COMMIT_PROMPT_CODEX_PLAN: &str = "/commit\n\nThis is a planning turn: do not \
stage, commit, or modify anything — no `git add`, no `git commit`, no file writes. Review \
the working tree with a small number of read-only commands (`git status --short`, \
`git diff --stat`, and at most a few targeted diffs), then propose how you would split and \
word the commit. Finish by asking the user, in a single structured question tool call, two \
things: whether to proceed with the commit as proposed, and whether to also push the branch \
and its new commits to the remote afterwards. Stop once the answers arrive — the next turn \
executes them. Never open a pull request. That's Ship.";

pub const COMMIT_PROMPT_CODEX_EXECUTE: &str = "Now execute the commit. If you have not yet \
reviewed the working tree, review it now with read-only git commands first. Stage and commit \
per the plan and the user's answers. Push only if the user approved a push; if they declined, \
or if no answer was recorded, do not push. Never open a pull request. That's Ship.";

pub const PLAN_PROMPT_CODEX_SUFFIX: &str = "\n\nThis is a collaboration turn: you cannot \
write files and must not try. Read whatever you need, then ask every open question in a \
single structured question tool call, with concrete options, and draft the plan in the \
conversation for the user to react to. Do not write the plan document this turn — the next \
turn does that.";

pub const PLAN_PROMPT_CODEX_WRITE: &str = "Now write the plan document exactly as \
/create_plan specifies — same path, same frontmatter, same structure — incorporating the \
answers above. You are the only agent in this session: there is no parent to hand a draft \
back to and no subagent to delegate the writing to, so create the file yourself with your \
own tools rather than printing the plan in the conversation. If the previous turn produced \
no draft, do the research now and write the plan anyway. Ask no further questions and \
implement nothing.";

pub const RESEARCH_PROMPT_CODEX_SUFFIX: &str = "\n\nThis is a collaboration turn: you cannot \
write files and must not try. Explore whatever you need, then ask every open question in a \
single structured question tool call, with concrete options, and summarise what you found in \
the conversation for the user to react to. Do not write the research document this turn — the \
next turn does that.";

pub const RESEARCH_PROMPT_CODEX_WRITE: &str = "Now write the research document exactly as \
/research_codebase specifies — same path, same frontmatter, same structure — incorporating the \
answers above. You are the only agent in this session: there is no parent to hand findings \
back to and no subagent to delegate the writing to, so create the file yourself with your own \
tools rather than printing the document in the conversation. If the previous turn produced no \
findings, do the research now and write the document anyway. Ask no further questions and \
change no code.";

pub fn review_notes_path(workstream_id: &str) -> String {
    format!(".hyprlayer/review/{workstream_id}.jsonl")
}

/// One paragraph: it travels as a single argv value and is handed to subagents verbatim.
pub fn review_notes_instruction(workstream_id: &str) -> String {
    let path = review_notes_path(workstream_id);
    format!(
        "As you implement, leave review notes for the human who will review this diff: append one \
JSON object per line to `{path}` (create the directory if needed) with keys `path` \
(repo-relative), `line` (1-based, in the file as you leave it), `kind` (`note` or \
`outside_plan_scope`), `body` (one or two sentences, markdown), and `task` (the plan phase or \
task you were on). The reviewer reads each note beside its line without the plan or this \
conversation, so a note must stand on its own: name what it is about, and never lean on plan \
shorthand, earlier messages, or other notes. Leave a note only where the diff hides something \
the reviewer needs: why the code takes a non-obvious approach (a constraint, a gotcha, a \
rejected alternative), or an effect that reaches beyond the lines shown. Do not restate what \
the code does, narrate your steps, or leave a TODO. Use `outside_plan_scope` for any change the \
plan did not ask for, and say why it was needed. A note is never a question: settle each \
decision while you implement, and if one is genuinely the human's to make, stop and ask in the \
conversation before you build it. Few notes is normal; none is fine. Never stage or commit this \
file. When you delegate work to a subagent, include this paragraph verbatim in its prompt."
    )
}

/// Claude carries the instruction in its system prompt and Codex in `developer_instructions`.
pub fn implement_notes_suffix(
    harness: Harness,
    stage: Stage,
    workstream_id: &str,
) -> Option<String> {
    (harness == Harness::Opencode && stage == Stage::Implement)
        .then(|| format!("\n\n{}", review_notes_instruction(workstream_id)))
}

pub fn commit_prompt_default(harness: Harness) -> &'static str {
    match harness {
        Harness::Claude => COMMIT_PROMPT_DEFAULT,
        Harness::Codex => COMMIT_PROMPT_CODEX_PLAN,
        Harness::Opencode | Harness::Antigravity => COMMIT_PROMPT_NO_ASK_TOOL,
    }
}

pub fn codex_phase_two(
    harness: Harness,
    stage: Stage,
    bodies: &ActionPromptBodies,
) -> Option<&'static str> {
    if harness != Harness::Codex {
        return None;
    }
    match stage {
        Stage::Commit if bodies.commit.is_none() => Some(COMMIT_PROMPT_CODEX_EXECUTE),
        Stage::Plan => Some(PLAN_PROMPT_CODEX_WRITE),
        Stage::Research => Some(RESEARCH_PROMPT_CODEX_WRITE),
        _ => None,
    }
}

pub fn ship_prompt(base: &str) -> String {
    let base = base.trim_prefix("origin/");
    SHIP_PROMPT_TEMPLATE.replace("{{base_branch}}", base)
}

#[derive(Debug, Clone, Default)]
pub struct PromptVars {
    pub branch: String,
    pub base_branch: String,
    pub changed_files: String,
    pub diff: String,
    pub last_commit: String,
}

pub fn substitute_vars(body: &str, vars: &PromptVars) -> String {
    fill(
        body,
        &[
            ("{{branch}}", &vars.branch),
            ("{{base_branch}}", &vars.base_branch),
            ("{{changed_files}}", &vars.changed_files),
            ("{{diff}}", &vars.diff),
            ("{{last_commit}}", &vars.last_commit),
        ],
    )
}

pub const REVISE_PROMPT: &str = "A pull request already exists for this branch. Address the outstanding feedback, then \
commit and push the fixes to the same branch. Do not open a new pull request.";

fn skill_prompt(skill: &str, input: &str) -> String {
    if input.is_empty() {
        skill.to_string()
    } else {
        format!("{skill} {input}")
    }
}

#[derive(Debug, Clone, Default)]
pub struct ActionPromptBodies {
    pub commit: Option<String>,
    pub ship: Option<String>,
}

fn action_prompt(body: &str, input: &str) -> String {
    if input.is_empty() {
        body.to_string()
    } else if body.starts_with('/') && !body.contains('\n') {
        format!("{body} {input}")
    } else {
        format!("{body}\n\n{input}")
    }
}

pub fn compose_prompt(
    stage: Stage,
    input: &str,
    base_branch: &str,
    bodies: &ActionPromptBodies,
    harness: Harness,
) -> String {
    let input = input.trim();
    match stage {
        Stage::General => input.to_string(),
        Stage::Ship => {
            let body = bodies
                .ship
                .clone()
                .unwrap_or_else(|| ship_prompt(base_branch));
            action_prompt(&body, input)
        }
        Stage::Revise => action_prompt(REVISE_PROMPT, input),
        Stage::Commit => action_prompt(
            bodies
                .commit
                .as_deref()
                .unwrap_or_else(|| commit_prompt_default(harness)),
            input,
        ),
        Stage::Plan if harness == Harness::Codex => {
            let mut p = skill_prompt(Stage::Plan.command().expect("plan has a command"), input);
            p.push_str(PLAN_PROMPT_CODEX_SUFFIX);
            p
        }
        Stage::Research if harness == Harness::Codex => {
            let mut p = skill_prompt(
                Stage::Research.command().expect("research has a command"),
                input,
            );
            p.push_str(RESEARCH_PROMPT_CODEX_SUFFIX);
            p
        }
        Stage::Validate if leading_command(input).is_some() => input.to_string(),
        _ => skill_prompt(
            stage.command().expect("skill-driven stage has a command"),
            input,
        ),
    }
}

/// A stage's first turn for `harness`, before its attached docs.
pub fn stage_prompt(
    harness: Harness,
    stage: Stage,
    input: &str,
    base_branch: &str,
    bodies: &ActionPromptBodies,
    workstream_id: &str,
) -> String {
    let mut prompt = compose_prompt(stage, input, base_branch, bodies, harness);
    if let Some(suffix) = implement_notes_suffix(harness, stage, workstream_id) {
        prompt.push_str(&suffix);
    }
    prompt
}

/// A first turn composed for another harness, recomposed for `harness`; any other text is kept.
pub fn recompose_first_turn(
    harness: Harness,
    stage: Stage,
    input: &str,
    base_branch: &str,
    bodies: &ActionPromptBodies,
    workstream_id: &str,
    text: &str,
) -> String {
    let composed = |h| stage_prompt(h, stage, input, base_branch, bodies, workstream_id);
    // The longest match: codex's plan prompt extends claude's.
    [
        Harness::Claude,
        Harness::Codex,
        Harness::Opencode,
        Harness::Antigravity,
    ]
    .into_iter()
    .map(composed)
    .filter(|p| text.starts_with(p.as_str()))
    .max_by_key(String::len)
    .map_or_else(
        || text.to_string(),
        |p| composed(harness) + &text[p.len()..],
    )
}

pub const PTY_SHIP_DESCRIBE: &str = "Once the pull request is open, run /describe_pr to write \
its description.";

pub const PTY_SHIP_PROMPT_TEMPLATE: &str = "/commit\n\nOnce the commit lands, push the branch to \
its remote. Only after the commit and push succeed, open a pull request against \
`{{base_branch}}` with a clear title and a short placeholder body.";

/// A stage's first turn for a PTY agent: one turn, so ship describes the PR itself and codex
/// skips its two-phase plan; `harness` is `None` for an engine the app doesn't drive natively.
pub fn pty_prompt(
    stage: Stage,
    input: &str,
    base_branch: &str,
    bodies: &ActionPromptBodies,
    harness: Option<Harness>,
    workstream_id: &str,
) -> String {
    let prompt = match stage {
        Stage::Ship => {
            let body = bodies.ship.clone().unwrap_or_else(|| {
                let base = base_branch.trim_prefix("origin/");
                PTY_SHIP_PROMPT_TEMPLATE.replace("{{base_branch}}", base)
            });
            let prompt = action_prompt(&body, input.trim());
            if body.contains("/describe_pr") {
                prompt
            } else {
                format!("{prompt}\n\n{PTY_SHIP_DESCRIBE}")
            }
        }
        Stage::Commit if bodies.commit.is_none() => {
            let body = match harness {
                Some(Harness::Claude) => COMMIT_PROMPT_DEFAULT,
                _ => COMMIT_PROMPT_NO_ASK_TOOL,
            };
            action_prompt(body, input.trim())
        }
        Stage::Implement => format!(
            "{}\n\n{}",
            compose_prompt(stage, input, base_branch, bodies, Harness::Claude),
            review_notes_instruction(workstream_id)
        ),
        _ => compose_prompt(stage, input, base_branch, bodies, Harness::Claude),
    };
    let own_command = stage == Stage::Validate && leading_command(input.trim()).is_some();
    if harness == Some(Harness::Claude) || stage == Stage::General || own_command {
        prompt
    } else {
        skill_in_prose(&prompt)
    }
}

/// Codex and Gemini read a leading unknown `/name` as a TUI command and refuse it.
fn skill_in_prose(prompt: &str) -> String {
    let Some(rest) = prompt.strip_prefix('/') else {
        return prompt.to_string();
    };
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (name, tail) = rest.split_at(end);
    match tail.strip_prefix(' ') {
        Some(args) => format!("Use the `{name}` skill on: {args}"),
        None => format!("Use the `{name}` skill.{tail}"),
    }
}

/// The user's own text inside a first turn `compose_prompt` + `append_docs`
/// wrapped, for rows that predate `first_input`. Action-body stages are not
/// recoverable.
pub fn recover_input(stage: Stage, prompt: &str) -> Option<String> {
    let prompt = prompt.split(DOCS_HEADER).next().unwrap_or(prompt).trim();
    let input = match (stage, stage.command()) {
        (Stage::General, _) => prompt,
        (Stage::Commit | Stage::Ship | Stage::Revise, _) | (_, None) => return None,
        (Stage::Validate, Some(command)) => {
            if let Some(rest) = prompt
                .strip_prefix(command)
                .and_then(|r| r.strip_prefix(' '))
            {
                rest
            } else if prompt != command && leading_command(prompt).is_some() {
                prompt
            } else {
                return None;
            }
        }
        (_, Some(command)) => {
            let rest = prompt.strip_prefix(command)?.strip_prefix(' ')?;
            [PLAN_PROMPT_CODEX_SUFFIX, RESEARCH_PROMPT_CODEX_SUFFIX]
                .iter()
                .find_map(|suffix| rest.strip_suffix(suffix))
                .unwrap_or(rest)
        }
    };
    let input = input.trim();
    (!input.is_empty()).then(|| input.to_string())
}

const ROOT_DIRS: &[&str] = &[
    "tmp",
    "var",
    "etc",
    "usr",
    "opt",
    "bin",
    "sbin",
    "proc",
    "sys",
    "mnt",
    "srv",
    "boot",
    "Users",
    "Applications",
    "Library",
    "System",
    "Volumes",
    "private",
];

pub fn is_non_building_command(text: &str) -> bool {
    let Some((line, _)) = leading_command(text.trim()) else {
        return false;
    };
    matches!(
        line.split(' ').next().unwrap_or_default(),
        "/validate_plan" | "/commit" | "/describe_pr" | "/create_plan" | "/research_codebase"
    )
}

/// A first line a CLI's prompt runs as a command (`/name` and arguments), and the text after it.
/// A trailing `\` is left out: Enter after it is a newline in claude's input, not a submit.
pub fn leading_command(text: &str) -> Option<(&str, &str)> {
    let (line, rest) = text.split_once('\n').unwrap_or((text, ""));
    let line = line.trim_end();
    let name = line.strip_prefix('/')?.split(' ').next()?;
    let named = !name.is_empty()
        && !ROOT_DIRS.contains(&name)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'));
    (named && !line.chars().any(char::is_control) && !line.ends_with('\\'))
        .then_some((line, rest.trim_start_matches(['\r', '\n'])))
}

/// `header` above `text`, or under its leading command, which runs only as the first line.
pub fn headed(header: &str, text: &str) -> String {
    match leading_command(text) {
        Some((command, rest)) if rest.trim().is_empty() => format!("{command}\n\n{header}"),
        Some((command, rest)) => format!("{command}\n\n{header}\n\n{rest}"),
        None => format!("{header}\n\n{text}"),
    }
}

const DOCS_HEADER: &str = "\n\nRelevant documents:";

pub fn append_docs(mut prompt: String, attached_docs: &[String]) -> String {
    if !attached_docs.is_empty() {
        prompt.push_str(DOCS_HEADER);
        for doc in attached_docs {
            prompt.push_str("\n- ");
            prompt.push_str(doc);
        }
    }
    prompt
}

pub fn without_appended(prompt: &str, docs: &[String]) -> Option<String> {
    let block = append_docs(String::new(), docs);
    let at = prompt.rfind(&block)?;
    let rest = &prompt[at + block.len()..];
    (rest.is_empty() || rest.starts_with("\n\n")).then(|| format!("{}{rest}", &prompt[..at]))
}

pub fn legacy_docs(prompt: &str) -> Option<(String, Vec<&str>)> {
    let (before, block) = prompt.rsplit_once(DOCS_HEADER.trim_start())?;
    let text = before
        .strip_suffix("\n\n")
        .or_else(|| before.strip_suffix("\r\n\r\n"))?;
    let block = block
        .trim_start_matches([' ', '\t', '\r'])
        .strip_prefix('\n')?;
    let lines: Vec<&str> = block.split_inclusive('\n').collect();
    let listed = lines
        .iter()
        .position(|line| line.trim().is_empty())
        .unwrap_or(lines.len());
    let docs = lines[..listed]
        .iter()
        .map(|line| line.trim().strip_prefix('-').map(str::trim))
        .collect::<Option<Vec<&str>>>()
        .filter(|docs| !docs.is_empty())?;
    let rest = lines[listed..].concat();
    let shown = match rest.trim() {
        "" => text.to_string(),
        rest => format!("{text}\n\n{rest}"),
    };
    Some((
        shown,
        docs.into_iter()
            .filter(|doc| is_absolute_doc(doc))
            .collect(),
    ))
}

pub fn is_system_prompt(prompt_name: &str) -> bool {
    prompt_name.starts_with("hyprlayer:")
}

fn is_absolute_doc(doc: &str) -> bool {
    let bytes = doc.as_bytes();
    let drive = bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    (doc.starts_with('/') || doc.starts_with("\\\\") || drive) && !doc.chars().any(char::is_control)
}

/// The `prompt_name` every iteration turn is sent under, so a client can tell it from a typed message.
pub const GOAL_PROMPT_NAME: &str = "hyprlayer:goal";

pub const RESTART_PROMPT_NAME: &str = "hyprlayer:restart";

pub const LEAD_NOTE: &str = "\n\nFor the agent: ";

pub fn from_hyprlayer(text: &str) -> bool {
    text.starts_with("[from hyprlayer]") || text.starts_with("[from hyprlayer · ")
}

pub const GOAL_PREAMBLE: &str = "Goal (checked after each turn): {condition}\nChecks: {checks}\n\
Work toward it and end your turn when you have made real progress. If you cannot continue \
without a decision from the user, write a line starting with NEEDS-HUMAN: and stop.";

pub const GOAL_CONTINUE: &str = "Continue toward the goal: {condition}\n\n\
The check after your last turn did not pass:\n{feedback}";

pub const GOAL_CUT_OFF: &str = "Your previous turn was cut off by a server restart.";

/// The Evaluator check's one-shot system prompt; the E2E claude stub routes on its first words.
pub const EVALUATOR_SYSTEM: &str = "You judge whether a coding goal is met, from the evidence given and nothing else. \
Reply with one JSON object and no other text: {\"met\": true or false, \"reason\": \"one sentence\"}.";

/// Mirrors `fixPrompt` in `src/features/review/validateFlow.ts`; the two must match.
pub fn fix_findings_prompt(findings: &[String]) -> String {
    let mut prompt = "Resolve these findings from the plan validation. Fix the real ones, and say which you left alone and why.\n".to_string();
    for finding in findings {
        prompt.push_str("\n- ");
        prompt.push_str(finding);
    }
    prompt
}

/// What a goal's validate session is told about the Command checks that already passed.
pub const VALIDATION_GOAL_NOTE: &str = "The app already ran these approved commands at {head} and each exited 0:\n\
{commands}\nTreat them as run; do not run them again.\n\
This run is report-only: do not edit the plan or any other file, change the plan's status, \
run `hyprlayer thoughts sync`, or ask about manual items, which stay with the person.\n\
Put your report under a `## Validation Report` heading.";

pub fn validation_goal_note(head: &str, commands: &[String]) -> String {
    fill(
        VALIDATION_GOAL_NOTE,
        &[("{head}", head), ("{commands}", &commands.join("\n"))],
    )
}

const PLAIN_PART: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 _./=:@+%-";

/// Claude allow rules for the approved commands a validate session may re-run. `--allowedTools`
/// is one space-joined argument, so only plain-word parts become rules; any other command still asks.
pub fn validate_allow_rules(commands: &[String]) -> Vec<String> {
    let mut rules: Vec<String> = Vec::new();
    for command in commands {
        let parts: Vec<&str> = command
            .split("&&")
            .flat_map(|part| part.split("||"))
            .flat_map(|part| part.split([';', '|']))
            .map(str::trim)
            .collect();
        let plain = parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| PLAIN_PART.contains(c)));
        if !plain {
            continue;
        }
        for part in parts {
            let rule = format!("Bash({part})");
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
    }
    rules
}

const GOAL_FEEDBACK_LINES: usize = 40;
const GOAL_LABEL_CHARS: usize = 80;

/// Iteration 1 states the goal; later ones carry the failed checks. `notes_suffix` rides on iteration 1 only.
pub fn goal_iteration_prompt(
    spec: &GoalSpec,
    n: u32,
    feedback: &[GoalCheckResult],
    cut_off: bool,
    notes_suffix: Option<&str>,
) -> String {
    if n <= 1 {
        let checks = spec
            .checks
            .iter()
            .map(|check| {
                let kind = goal_check_kind(check).as_str();
                match check {
                    GoalCheck::Command { cwd: Some(dir), .. } if !dir.trim().is_empty() => {
                        format!(
                            "{} ({kind}, run in {})",
                            goal_check_label(check),
                            dir.trim()
                        )
                    }
                    _ => format!("{} ({kind})", goal_check_label(check)),
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let preamble = fill(
            GOAL_PREAMBLE,
            &[("{condition}", &spec.condition), ("{checks}", &checks)],
        );
        let mut prompt = format!("{}\n\n{preamble}", spec.work_prompt);
        prompt.push_str(notes_suffix.unwrap_or_default());
        return prompt;
    }
    let mut sections = Vec::new();
    // A skill only expands when the message opens with its slash command.
    if let Some(command) = skill_command_line(spec) {
        sections.push(command.to_string());
    }
    if cut_off {
        sections.push(GOAL_CUT_OFF.to_string());
    }
    let continued = fill(
        GOAL_CONTINUE,
        &[
            ("{condition}", &spec.condition),
            ("{feedback}", &goal_feedback(feedback)),
        ],
    );
    // A cut-off turn ran no checks, so there is no failure to report.
    if feedback.is_empty() {
        sections.push(
            continued
                .split("\n\n")
                .next()
                .unwrap_or_default()
                .to_string(),
        );
    } else {
        sections.push(continued);
    }
    sections.join("\n\n")
}

/// How a check is named to the agent and in its result.
pub fn goal_check_label(check: &GoalCheck) -> String {
    match check {
        GoalCheck::Command { command, label, .. } => label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map_or_else(|| command_summary(command), str::to_string),
        GoalCheck::PlanBoxes { phase: None, .. } => "plan boxes".to_string(),
        GoalCheck::PlanBoxes {
            phase: Some(phase), ..
        } => format!("plan boxes (phase {phase})"),
        GoalCheck::Evaluator { .. } => "evaluator".to_string(),
        GoalCheck::Validation { .. } => "validation".to_string(),
    }
}

pub fn goal_check_kind(check: &GoalCheck) -> GoalCheckKind {
    match check {
        GoalCheck::Command { .. } => GoalCheckKind::Command,
        GoalCheck::PlanBoxes { .. } => GoalCheckKind::PlanBoxes,
        GoalCheck::Evaluator { .. } => GoalCheckKind::Evaluator,
        GoalCheck::Validation { .. } => GoalCheckKind::Validation,
    }
}

fn command_summary(command: &str) -> String {
    let line = command
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= GOAL_LABEL_CHARS {
        return line.to_string();
    }
    let cut: String = line.chars().take(GOAL_LABEL_CHARS).collect();
    format!("{cut}…")
}

/// The slash command a skill-sourced goal opens with; other sources carry none.
fn skill_command_line(spec: &GoalSpec) -> Option<&str> {
    matches!(
        spec.source,
        GoalSource::Plan | GoalSource::PlanPhase | GoalSource::Research
    )
    .then(|| spec.work_prompt.lines().next())
    .flatten()
    .map(str::trim)
    .filter(|line| line.starts_with('/'))
}

fn goal_feedback(results: &[GoalCheckResult]) -> String {
    results
        .iter()
        .filter(|result| result.outcome != GoalCheckOutcome::Pass)
        .take(GOAL_FEEDBACK_LINES)
        .map(|result| {
            // A validation's findings are its output tail, one per line, in today's Fix-all wording.
            if result.kind == GoalCheckKind::Validation
                && result.outcome == GoalCheckOutcome::Fail
                && !result.output_tail.trim().is_empty()
            {
                let findings: Vec<String> = result
                    .output_tail
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
                return fix_findings_prompt(&findings);
            }
            format!(
                "{} — {} — {}",
                result.label,
                result.outcome.as_str(),
                feedback_detail(result)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The reason, then the output tail, flattened so each check stays on one line.
fn feedback_detail(result: &GoalCheckResult) -> String {
    let lines: Vec<&str> = result
        .reason
        .as_deref()
        .into_iter()
        .flat_map(str::lines)
        .chain(result.output_tail.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return result.exit_code.map_or_else(
            || "no output".to_string(),
            |code| format!("exit code {code}"),
        );
    }
    lines.join(" ⏎ ")
}

/// One left-to-right pass, so a placeholder typed into a user's text is never expanded.
fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((at, token, value)) = vars
        .iter()
        .filter_map(|&(token, value)| rest.find(token).map(|at| (at, token, value)))
        .min_by_key(|&(at, ..)| at)
    {
        out.push_str(&rest[..at]);
        out.push_str(value);
        rest = &rest[at + token.len()..];
    }
    out.push_str(rest);
    out
}
