//! changelog.json's entry for a release being cut. A complete entry passes. Otherwise `claude -p` drafts what
//! is blank: headless, the draft is written and passes; at a terminal it is written for review and the cut
//! stops. A dry run prints a draft and writes nothing.

use anyhow::{anyhow, bail, Context, Result};
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::path::Path;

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

/// An entry, its keys kept in the file's order.
type Entry = IndexMap<String, Value>;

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

struct Changelog {
    file: std::path::PathBuf,
    json: IndexMap<String, Value>,
    existing: Option<Entry>,
    others: Vec<Entry>,
}

impl Changelog {
    fn load(root: &Path, version: &str) -> Result<Self> {
        let file = root.join("changelog.json");
        // One map, so `versions` keeps its place among the other top-level keys when the file is written back.
        let mut json: IndexMap<String, Value> = match std::fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str(&text).context("parsing changelog.json")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => IndexMap::new(),
            Err(e) => return Err(e).context("reading changelog.json"),
        };
        let versions: Vec<Entry> = match json.get_mut("versions") {
            Some(v) => serde_json::from_value(std::mem::take(v))
                .context("changelog.json's versions is not a list of entries")?,
            None => {
                json.insert("versions".into(), Value::Null);
                Vec::new()
            }
        };
        let (existing, others) = match versions.first() {
            Some(first) if field(first, "version").as_str() == Some(version) => {
                (Some(first.clone()), versions[1..].to_vec())
            }
            _ => (None, versions),
        };
        Ok(Self {
            file,
            json,
            existing,
            others,
        })
    }

    /// The existing entry with `fields` over it, first; the rest of the file as it was.
    fn save(&self, version: &str, fields: Entry) -> Result<Entry> {
        let mut entry = self.existing.clone().unwrap_or_default();
        entry.insert("version".into(), json!(version));
        entry.insert("date".into(), json!(today()));
        entry.extend(fields);
        let versions: Vec<&Entry> = std::iter::once(&entry).chain(&self.others).collect();
        #[derive(serde::Serialize)]
        #[serde(untagged)]
        enum Field<'a> {
            Kept(&'a Value),
            Versions(&'a [&'a Entry]),
        }
        let mut out: IndexMap<&str, Field> = self
            .json
            .iter()
            .map(|(k, v)| (k.as_str(), Field::Kept(v)))
            .collect();
        out.insert("versions", Field::Versions(&versions));
        crate::files::write(&self.file, &format!("{}\n", pretty(&out)))?;
        Ok(entry)
    }
}

fn commits(root: &Path, since: &str) -> Result<String> {
    // Untrimmed, as the prompt has always had it.
    let out = std::process::Command::new("git")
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
    let mut child = match Command::new("claude")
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
            bail!("the claude CLI is not on PATH")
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

fn fields(summary: String, notes: Vec<String>) -> Entry {
    IndexMap::from_iter([
        ("summary".to_string(), json!(summary)),
        ("notes".to_string(), json!(notes)),
    ])
}

pub fn ensure(root: &Path, opts: &Options) -> Result<()> {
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
    let show = |summary: &str, notes: &[String]| {
        println!(
            "{}",
            pretty(&plain(&IndexMap::from_iter([
                ("version".to_string(), json!(version)),
                ("summary".to_string(), json!(summary)),
                ("notes".to_string(), json!(notes)),
            ])))
        )
    };

    if opts.dry_run {
        let (summary, notes) = draft(root, opts, &changelog.others, &candidates)?;
        show(&summary, &notes);
        return Ok(());
    }
    if changelog.existing.as_ref().is_some_and(complete) {
        let entry = changelog.save(version, Entry::new())?;
        if words(&text(field(&entry, "summary"))) > MAX_SUMMARY_WORDS {
            eprintln!("  ⚠ summary >{MAX_SUMMARY_WORDS} words: it renders in a narrow card.");
        }
        println!("✓ changelog.json has the {version} entry");
        return Ok(());
    }

    let drafted = draft(root, opts, &changelog.others, &candidates);
    if let (Err(e), true) = (&drafted, opts.headless) {
        bail!(
            "could not write the {version} changelog entry, so changelog.json is unchanged: {e:#}\n  \
             Write it by hand, then re-run: {}",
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
    let (source_summary, source_notes) = match &drafted {
        Ok(d) => d.clone(),
        Err(_) => fallback(),
    };
    let existing = changelog.existing.clone().unwrap_or_default();
    let kept = bullets(field(&existing, "notes"));
    let notes = if !kept.is_empty() { kept } else { source_notes };
    let notes = if notes.is_empty() {
        vec![String::new()]
    } else {
        notes
    };
    let summary = Some(text(field(&existing, "summary")))
        .filter(|s| !s.is_empty())
        .unwrap_or(source_summary);
    let entry = changelog.save(version, fields(summary, notes))?;
    let (summary, notes) = (
        text(field(&entry, "summary")),
        bullets(field(&entry, "notes")),
    );
    match drafted {
        _ if opts.headless => {
            println!("✓ changelog.json has the AI-written {version} entry:");
            show(&summary, &notes);
            Ok(())
        }
        Ok(_) => {
            show(&summary, &notes);
            bail!(
                "changelog.json holds an AI draft of the {version} entry: review and edit it, then re-run: {}",
                opts.rerun
            )
        }
        Err(e) => {
            eprintln!("! no AI draft: {e:#}");
            bail!(
                "changelog.json needs the {version} entry: write its \"summary\" ({MAX_SUMMARY_WORDS} words at most) \
                 and at least one \"notes\" bullet, both user-facing, then re-run: {}",
                opts.rerun
            )
        }
    }
}
