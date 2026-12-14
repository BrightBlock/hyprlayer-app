//! changelog.json's entry for a release being cut. A complete entry in changelog.json passes. Otherwise
//! `claude -p` drafts one into target/desktop-release/changelog/<version>.json, out of the tree, and the cut
//! inserts it into changelog.json only when it commits: a run that stops before then leaves the tree clean.
//! Headless, the draft passes; at a terminal the cut stops for its review. A later run for the same version
//! reuses the draft when HEAD is the commit it was drafted from, and drafts again when main moved, since the
//! kept one does not cover the new commits. A dry run prints a draft and writes nothing.

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const TIMEOUT_SECS: u64 = 180;
const ATTEMPTS: usize = 2;
const MAX_LOG_CHARS: usize = 300_000;
const MAX_SUMMARY_WORDS: usize = 15;

pub struct Options<'a> {
    pub version: &'a str,
    pub since: &'a str,
    pub promote: bool,
    pub headless: bool,
    pub rerun: &'a str,
    pub dry_run: bool,
}

/// An entry, written out in its keys' order.
pub type Entry = IndexMap<String, Value>;

const NULL: Value = Value::Null;

fn field<'a>(entry: &'a Entry, key: &str) -> &'a Value {
    entry.get(key).unwrap_or(&NULL)
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

fn bullets(notes: &Value) -> Vec<String> {
    notes
        .as_array()
        .map(|ns| ns.iter().map(text).filter(|n| !n.is_empty()).collect())
        .unwrap_or_default()
}

fn words(summary: &str) -> usize {
    summary.split_whitespace().count()
}

fn complete(entry: &Entry) -> bool {
    !text(field(entry, "summary")).is_empty() && !bullets(field(entry, "notes")).is_empty()
}

fn plain(entry: &Entry) -> Entry {
    IndexMap::from_iter([
        ("version".to_string(), field(entry, "version").clone()),
        ("summary".to_string(), json!(text(field(entry, "summary")))),
        ("notes".to_string(), json!(bullets(field(entry, "notes")))),
    ])
}

fn pretty(value: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn today() -> String {
    crate::files::utc_now().chars().take(10).collect()
}

/// changelog.json's entries, read only: the cut inserts the new one with `insert`, which keeps every other byte.
struct Changelog {
    existing: Option<Entry>,
    others: Vec<Entry>,
}

impl Changelog {
    fn load(root: &Path, version: &str) -> Result<Self> {
        let versions: Vec<Entry> = match std::fs::read_to_string(root.join("changelog.json")) {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .context("parsing changelog.json")?
                .get("versions")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .context("changelog.json's versions is not a list of entries")?
                .unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).context("reading changelog.json"),
        };
        let (existing, others) = match versions.first() {
            Some(first) if field(first, "version").as_str() == Some(version) => {
                (Some(first.clone()), versions[1..].to_vec())
            }
            _ => (None, versions),
        };
        Ok(Self { existing, others })
    }
}

/// Where the cut keeps `version`'s drafted entry until it commits it.
pub fn draft_path(root: &Path, version: &str) -> PathBuf {
    crate::config::out_dir(root)
        .join("changelog")
        .join(format!("{version}.json"))
}

/// A drafted entry and the commit it was drafted from. The file is for a person to edit too.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Draft {
    pub commit: String,
    pub entry: Entry,
}

impl Draft {
    pub fn kept(root: &Path, version: &str) -> Option<Self> {
        crate::files::read(&draft_path(root, version)).and_then(|t| serde_json::from_str(&t).ok())
    }

    pub fn complete(&self) -> bool {
        complete(&self.entry)
    }

    fn save(&self, root: &Path, version: &str) -> Result<PathBuf> {
        let path = draft_path(root, version);
        crate::files::write(&path, &format!("{}\n", pretty(self)))?;
        Ok(path)
    }
}

/// What the cut commits as the entry: changelog.json's own, or a draft it inserts.
pub enum Prepared {
    InTree,
    Draft(Entry),
}

/// changelog.json with `entry`, dated today, first in its versions: every byte around it as it was, the new one
/// indented as the file indents its entries. Checked by parsing the result back.
pub fn insert(root: &Path, entry: &Entry) -> Result<()> {
    let file = root.join("changelog.json");
    let mut dated = Entry::new();
    dated.insert("version".into(), field(entry, "version").clone());
    dated.insert("date".into(), json!(today()));
    dated.extend(
        entry
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "version" | "date"))
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    let version = text(field(&dated, "version"));
    if crate::cmd::dry_run() {
        println!(
            "  \x1b[2mwould insert the drafted {version} entry first in changelog.json\x1b[0m"
        );
        return Ok(());
    }
    let before = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{\n  \"versions\": []\n}\n".into(),
        Err(e) => return Err(e).context("reading changelog.json"),
    };
    let after = inserted(&before, &dated)?;
    let mut expected: Value = serde_json::from_str(&before).context("parsing changelog.json")?;
    expected["versions"]
        .as_array_mut()
        .context("changelog.json's versions is not a list")?
        .insert(0, serde_json::to_value(&dated)?);
    let got: Value =
        serde_json::from_str(&after).context("the inserted changelog.json does not parse")?;
    if got != expected {
        bail!("inserting the {version} entry would change changelog.json's other entries");
    }
    crate::files::write(&file, &after)
}

/// `text` with `entry` as the first element of its top-level "versions" array.
fn inserted(text: &str, entry: &Entry) -> Result<String> {
    let key = text
        .match_indices("\"versions\"")
        .map(|(at, _)| at)
        .find(|&at| !text[..at].ends_with('\\'))
        .context("changelog.json has no \"versions\"")?;
    let after_key = &text[key + "\"versions\"".len()..];
    let open = key
        + "\"versions\"".len()
        + after_key
            .trim_start()
            .strip_prefix(':')
            .map(|rest| after_key.len() - rest.trim_start().len())
            .filter(|&at| after_key[at..].starts_with('['))
            .context("changelog.json's \"versions\" is not a list")?;
    let line_start = text[..key].rfind('\n').map_or(0, |n| n + 1);
    let unit = &text[line_start..key];
    let rest = &text[open + 1..];
    let first = rest.len() - rest.trim_start().len();
    let empty = rest[first..].starts_with(']');
    let indent = match (empty, rest[..first].rfind('\n')) {
        (false, Some(nl)) => rest[nl + 1..first].to_string(),
        _ => unit.repeat(2),
    };
    let body = {
        use serde::Serialize;
        let mut out = Vec::new();
        let unit_bytes = if unit.is_empty() {
            b"  ".as_slice()
        } else {
            unit.as_bytes()
        };
        entry.serialize(&mut serde_json::Serializer::with_formatter(
            &mut out,
            serde_json::ser::PrettyFormatter::with_indent(unit_bytes),
        ))?;
        String::from_utf8(out)?.replace('\n', &format!("\n{indent}"))
    };
    Ok(match empty {
        true => format!(
            "{}[\n{indent}{body}\n{unit}{}",
            &text[..open],
            &rest[first..]
        ),
        false => format!("{}[\n{indent}{body},{}", &text[..open], rest),
    })
}

/// The claude CLI: on PATH, or where its installer puts it, ~/.local/bin, which a plain ssh session's PATH
/// often lacks.
pub fn claude() -> Option<PathBuf> {
    crate::cmd::have("claude")
        .then(|| PathBuf::from("claude"))
        .or_else(|| Some(crate::config::home().join(".local/bin/claude")).filter(|p| p.is_file()))
}

fn commits(root: &Path, since: &str) -> Result<String> {
    // Untrimmed, as the prompt has always had it.
    let out = std::process::Command::new("git")
        .envs(crate::config::child_env())
        .args([
            "log",
            "--no-merges",
            "--format=%s%n%b",
            &format!("{since}..HEAD"),
        ])
        .current_dir(root)
        .output()
        .context("running git log")?;
    if !out.status.success() {
        bail!(
            "git log {since}..HEAD failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let log = String::from_utf8_lossy(&out.stdout).into_owned();
    if log.len() > MAX_LOG_CHARS {
        eprintln!("! the commit log is long: drafting from its newest {MAX_LOG_CHARS} characters");
    }
    Ok(log.chars().take(MAX_LOG_CHARS).collect())
}

fn prompt(root: &Path, opts: &Options, others: &[Entry], candidates: &[Entry]) -> Result<String> {
    let examples: Vec<Entry> = others
        .iter()
        .filter(|e| complete(e) && !candidates.contains(e))
        .take(2)
        .map(plain)
        .collect();
    let version = opts.version;
    let source = if opts.promote {
        format!(
            "Version {version} is the stable release of the release candidates below, oldest first. Condense their
notes into one entry for someone coming from the previous stable release, who never ran a candidate. Merge
duplicates. Drop every note that only made sense for a candidate: Dev builds, rough edges, and switching
release channels or going back from the candidate to the older version.

<release_candidates>
{}
</release_candidates>",
            pretty(&candidates.iter().map(plain).collect::<Vec<_>>())
        )
    } else {
        format!(
            "Write the entry for version {version} from the commit messages since {}.

<commits>
{}
</commits>",
            opts.since,
            commits(root, opts.since)?
        )
    };
    Ok(format!(
        r#"{source}

Reply with JSON only, no code fence and no other text: {{"summary": "...", "notes": ["..."]}}

Rules:
- Only what a user of the app would notice: new features, visible fixes, and setup steps people must do.
- Leave out refactors, tests, CI, release scripts, signing, validation and documentation changes.
- Claim nothing the source does not say.
- No internal names a user never sees, such as UI frameworks, crates or code identifiers.
- "summary" is one sentence of at most {MAX_SUMMARY_WORDS} words.
- "notes" holds 2 to 6 short bullets.
- Plain English in the voice of the examples. No marketing words.
- If nothing in the source is user-facing, reply with
  {{"summary": "Maintenance release.", "notes": ["No changes you should notice."]}}

Entries from earlier releases, as examples of the voice. Do not repeat their content:
<examples>
{}
</examples>"#,
        pretty(&examples)
    ))
}

fn parse(reply: &str) -> Result<(String, Vec<String>)> {
    let trimmed = reply.trim();
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed);
    let unfenced = unfenced.strip_suffix("```").unwrap_or(unfenced).trim();
    let json: Value = serde_json::from_str(unfenced).map_err(|e| anyhow!("{e}"))?;
    let summary = text(&json["summary"]);
    let notes = bullets(&json["notes"]);
    if summary.is_empty() {
        bail!("the summary is empty");
    }
    if words(&summary) > MAX_SUMMARY_WORDS {
        bail!(
            "the summary has {} words, over {MAX_SUMMARY_WORDS}",
            words(&summary)
        );
    }
    if notes.is_empty() {
        bail!("there are no notes");
    }
    Ok((summary, notes))
}

fn model() -> String {
    crate::config::env("CHANGELOG_MODEL").unwrap_or_else(|| "sonnet".into())
}

/// Runs outside the repo with customizations and tools off: commit messages are the input, not instructions.
fn ask_claude(input: &str) -> Result<String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let program = claude().context(
        "the claude CLI is not on PATH, nor in ~/.local/bin: install it, or put it on PATH",
    )?;
    let mut child = match Command::new(&program)
        .envs(crate::config::child_env())
        .args([
            "-p",
            "--model",
            &model(),
            "--safe-mode",
            "--tools",
            "",
            "--no-session-persistence",
            "--system-prompt",
            "You write release notes for a desktop app and reply with JSON only.",
        ])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("the claude CLI is not at {}", program.display())
        }
        other => other?,
    };
    let mut stdin = child.stdin.take().context("claude's stdin")?;
    let input = input.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        })
    };
    let stdout = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = drain(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(TIMEOUT_SECS);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("claude gave no answer in {TIMEOUT_SECS}s");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    let _ = writer.join();
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    if !status.success() {
        let said = Some(stderr.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(stdout.trim());
        let tail: String = said
            .chars()
            .rev()
            .take(500)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        bail!("claude failed: {tail}");
    }
    Ok(stdout)
}

fn draft(
    root: &Path,
    opts: &Options,
    others: &[Entry],
    candidates: &[Entry],
) -> Result<(String, Vec<String>)> {
    if opts.promote && candidates.is_empty() {
        bail!(
            "changelog.json has no {}-rc.N entries to condense",
            opts.version
        );
    }
    let input = prompt(root, opts, others, candidates)?;
    eprintln!(
        "→ Drafting the {} changelog entry with claude ({})",
        opts.version,
        model()
    );
    for attempt in 1.. {
        let reply = ask_claude(&input)?;
        match parse(&reply) {
            Ok(drafted) => return Ok(drafted),
            Err(e) if attempt == ATTEMPTS => {
                bail!("claude's reply was rejected: {e}\n{}", reply.trim())
            }
            Err(e) => eprintln!("! claude's reply was rejected ({e}): asking again"),
        }
    }
    unreachable!()
}

pub fn ensure(root: &Path, opts: &Options) -> Result<Prepared> {
    let version = opts.version;
    let changelog = Changelog::load(root, version)?;
    let candidates: Vec<Entry> = if opts.promote {
        let prefix = format!("{version}-rc.");
        let mut rcs: Vec<Entry> = changelog
            .others
            .iter()
            .filter(|e| text(field(e, "version")).starts_with(&prefix))
            .cloned()
            .collect();
        rcs.reverse();
        rcs
    } else {
        Vec::new()
    };
    let show = |entry: &Entry| println!("{}", pretty(&plain(entry)));

    if opts.dry_run {
        let (summary, notes) = draft(root, opts, &changelog.others, &candidates)?;
        show(&entry_of(version, summary, notes));
        return Ok(Prepared::InTree);
    }
    match &changelog.existing {
        Some(entry) if complete(entry) => {
            if words(&text(field(entry, "summary"))) > MAX_SUMMARY_WORDS {
                eprintln!("  ⚠ summary >{MAX_SUMMARY_WORDS} words: it renders in a narrow card.");
            }
            println!("✓ changelog.json has the {version} entry");
            return Ok(Prepared::InTree);
        }
        Some(_) => bail!(
            "changelog.json's {version} entry needs a \"summary\" and at least one \"notes\" bullet: finish it, \
             or remove it to have claude draft one, then re-run: {}",
            opts.rerun
        ),
        None => {}
    }

    let head = crate::git::head(root)?;
    let path = draft_path(root, version);
    match Draft::kept(root, version) {
        Some(kept) if kept.commit == head && kept.complete() => {
            println!(
                "✓ reusing the {version} draft kept from an earlier run at {}:",
                path.display()
            );
            show(&kept.entry);
            return Ok(Prepared::Draft(kept.entry));
        }
        Some(kept) if kept.commit == head => bail!(
            "the {version} draft at {} needs a \"summary\" and at least one \"notes\" bullet: finish it, or \
             delete it to have claude draft again, then re-run: {}",
            path.display(),
            opts.rerun
        ),
        Some(kept) => {
            let old = path.with_extension("json.old");
            std::fs::rename(&path, &old)?;
            eprintln!(
                "! main moved since the kept {version} draft ({}), so it misses the newer commits: drafting again. \
                 The old one is at {}",
                crate::git::short(root, &kept.commit),
                old.display()
            );
        }
        None => {}
    }

    let drafted = draft(root, opts, &changelog.others, &candidates);
    if let (Err(e), true) = (&drafted, opts.headless) {
        bail!(
            "could not draft the {version} changelog entry, so nothing was written: {e:#}\n  \
             Write it in changelog.json by hand, then re-run: {}",
            opts.rerun
        );
    }
    // Without a draft, the stub a human fills in: blank, or for a promote the candidates' own notes.
    let fallback = || {
        let summary = candidates
            .last()
            .map(|e| text(field(e, "summary")))
            .unwrap_or_default();
        let mut notes: Vec<String> = Vec::new();
        candidates
            .iter()
            .flat_map(|e| bullets(field(e, "notes")))
            .for_each(|n| {
                if !notes.contains(&n) {
                    notes.push(n)
                }
            });
        (summary, notes)
    };
    let (summary, notes) = match &drafted {
        Ok(d) => d.clone(),
        Err(_) => fallback(),
    };
    let notes = if notes.is_empty() {
        vec![String::new()]
    } else {
        notes
    };
    let kept = Draft {
        commit: head,
        entry: entry_of(version, summary, notes),
    };
    let path = kept.save(root, version)?;
    match drafted {
        _ if opts.headless => {
            println!(
                "✓ the AI-written {version} entry, kept at {} until the cut commits it:",
                path.display()
            );
            show(&kept.entry);
            Ok(Prepared::Draft(kept.entry))
        }
        Ok(_) => {
            show(&kept.entry);
            bail!(
                "{} holds an AI draft of the {version} entry: review and edit it (or write the entry in changelog.json \
                 instead), then re-run: {}",
                path.display(),
                opts.rerun
            )
        }
        Err(e) => {
            eprintln!("! no AI draft: {e:#}");
            bail!(
                "the {version} entry is missing: write its \"summary\" ({MAX_SUMMARY_WORDS} words at most) and at least \
                 one \"notes\" bullet, both user-facing, in {} (or in changelog.json), then re-run: {}",
                path.display(),
                opts.rerun
            )
        }
    }
}

fn entry_of(version: &str, summary: String, notes: Vec<String>) -> Entry {
    IndexMap::from_iter([
        ("version".to_string(), json!(version)),
        ("summary".to_string(), json!(summary)),
        ("notes".to_string(), json!(notes)),
    ])
}
