use std::path::{Path, PathBuf};
use std::process::Command;

use super::{App, EditorKind, Found, Registry};

const ENTRY_GROUP: &str = "[Desktop Entry]";

pub fn system(home: Option<PathBuf>) -> Registry {
    let env_dirs = |var: &str| {
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map(|v| {
                std::env::split_paths(&v)
                    .filter(|dir| dir.is_absolute())
                    .collect::<Vec<_>>()
            })
            .filter(|dirs| !dirs.is_empty())
    };
    let data_home = env_dirs("XDG_DATA_HOME")
        .and_then(|dirs| dirs.into_iter().next())
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let data_dirs = env_dirs("XDG_DATA_DIRS").unwrap_or_else(|| {
        vec![
            PathBuf::from("/usr/local/share"),
            PathBuf::from("/usr/share"),
        ]
    });
    // WHY: a desktop launched outside a login shell can miss the dirs flatpak's and snap's
    // profile scripts add to XDG_DATA_DIRS.
    let exports = home
        .map(|h| h.join(".local/share/flatpak/exports/share"))
        .into_iter()
        .chain(["/var/lib/flatpak/exports/share", "/var/lib/snapd/desktop"].map(PathBuf::from));
    let dirs =
        data_home
            .into_iter()
            .chain(data_dirs)
            .chain(exports)
            .fold(Vec::new(), |mut dirs, dir| {
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
                dirs
            });
    Registry {
        data_dirs: dirs,
        ..Registry::default()
    }
}

pub struct Index<'a>(&'a Registry);

pub fn index(registry: &Registry) -> Index<'_> {
    Index(registry)
}

pub fn find(index: &Index, app: &App) -> Option<Found> {
    let registry = index.0;
    let entries: Vec<(PathBuf, Entry)> = app
        .desktop_ids
        .iter()
        .filter_map(|id| registered(registry, id))
        .collect();
    let usable = entries
        .iter()
        .find(|(_, entry)| entry.usable(&registry.path))
        .map(|(path, entry)| Found {
            open_with: path.to_string_lossy().into_owned(),
            bundle: None,
            icon: entry.icon.as_deref().and_then(png_icon),
        });
    // WHY: Hidden=true is the user deleting the app, so PATH must not bring it back.
    match usable {
        Some(found) => Some(found),
        None if entries.iter().any(|(_, entry)| entry.hidden) => None,
        None => on_path(registry, app),
    }
}

pub fn launch(open_with: &str, target: &str) -> Result<Command, String> {
    if !open_with.ends_with(".desktop") {
        let mut command = Command::new(open_with);
        command.arg(target);
        return Ok(command);
    }
    let path = Path::new(open_with);
    let text = std::fs::read_to_string(path).map_err(|e| format!("{open_with}: {e}"))?;
    let entry = Entry::parse(&text);
    let exec = entry
        .exec
        .as_deref()
        .ok_or_else(|| format!("{open_with} has no Exec"))?;
    let mut args = expand(&split(exec), target, &entry, path);
    // WHY: with no %f/%u code the spec appends the target; a terminal opens in it as its cwd instead.
    if !args.consumed && !entry.terminal {
        args.words.push(target.to_string());
    }
    let args = args.words;
    let (program, rest) = args
        .split_first()
        .ok_or_else(|| format!("{open_with}'s Exec is empty"))?;
    let mut command = Command::new(program);
    command.args(rest);
    Ok(command)
}

const SLOT: &str = "\u{1}hyprlayer-remote\u{1}";

// WHY: a remote takes several words where the entry's field code takes one target, so the
// target's slot is filled with all of them; an entry that embeds it in a word can't take them.
pub fn launch_remote(open_with: &str, _app: &App, args: &[String]) -> Result<Command, String> {
    if !open_with.ends_with(".desktop") {
        let mut command = Command::new(open_with);
        command.args(args);
        return Ok(command);
    }
    let path = Path::new(open_with);
    let text = std::fs::read_to_string(path).map_err(|e| format!("{open_with}: {e}"))?;
    let entry = Entry::parse(&text);
    let exec = entry
        .exec
        .as_deref()
        .ok_or_else(|| format!("{open_with} has no Exec"))?;
    let expanded = expand(&split(exec), SLOT, &entry, path);
    if expanded.words.iter().any(|w| w != SLOT && w.contains(SLOT)) {
        return Err(format!("{open_with}'s Exec can't take an SSH remote"));
    }
    let tail = if expanded.consumed { &[] } else { args };
    let words: Vec<String> = unforwarded(expanded.words)
        .into_iter()
        .flat_map(|w| match w == SLOT {
            true => args.to_vec(),
            false => vec![w],
        })
        .chain(tail.iter().cloned())
        .collect();
    let (program, rest) = words
        .split_first()
        .ok_or_else(|| format!("{open_with}'s Exec is empty"))?;
    let mut command = Command::new(program);
    command.args(rest);
    Ok(command)
}

// WHY: flathub's VS Code passes its own --extensions-dir, not `~/.vscode/extensions`.
pub fn own_extensions(open_with: &str, home: &Path) -> Option<PathBuf> {
    let text = open_with
        .ends_with(".desktop")
        .then(|| std::fs::read_to_string(open_with).ok())??;
    let id = Entry::parse(&text).flatpak?;
    Some(
        home.join(".var/app")
            .join(id)
            .join("data/vscode/extensions"),
    )
}

// WHY: flatpak takes every word between `@@` or `@@u` and `@@` for a local file.
fn unforwarded(words: Vec<String>) -> Vec<String> {
    let marked = words
        .windows(3)
        .position(|w| matches!(w[0].as_str(), "@@" | "@@u") && w[1] == SLOT && w[2] == "@@");
    words
        .into_iter()
        .enumerate()
        .filter(|(i, _)| marked.is_none_or(|at| *i != at && *i != at + 2))
        .map(|(_, word)| word)
        .collect()
}

// WHY: the first data dir holding `<id>.desktop` decides, so a user's Hidden copy masks the system's.
fn registered(registry: &Registry, id: &str) -> Option<(PathBuf, Entry)> {
    let path = registry
        .data_dirs
        .iter()
        .map(|dir| dir.join("applications").join(format!("{id}.desktop")))
        .find(|path| path.is_file())?;
    let entry = Entry::parse(&std::fs::read_to_string(&path).ok()?);
    Some((path, entry))
}

fn on_path(registry: &Registry, app: &App) -> Option<Found> {
    if matches!(app.kind, EditorKind::Terminal) {
        return None;
    }
    app.bins
        .iter()
        .find_map(|bin| program(&registry.path, bin))
        .map(|exe| Found {
            open_with: exe.to_string_lossy().into_owned(),
            bundle: None,
            icon: None,
        })
}

fn program(path: &[PathBuf], name: &str) -> Option<PathBuf> {
    let name = Path::new(name);
    if name.is_absolute() {
        return name.is_file().then(|| name.to_path_buf());
    }
    path.iter().map(|dir| dir.join(name)).find(|p| p.is_file())
}

fn png_icon(icon: &str) -> Option<String> {
    use base64::Engine;
    let path = Path::new(icon);
    let png = path.is_absolute()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let bytes = png.then(|| std::fs::read(path).ok()).flatten()?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[derive(Default)]
struct Entry {
    application: bool,
    name: Option<String>,
    exec: Option<String>,
    try_exec: Option<String>,
    icon: Option<String>,
    flatpak: Option<String>,
    hidden: bool,
    terminal: bool,
}

impl Entry {
    fn parse(text: &str) -> Self {
        text.lines()
            .map(str::trim)
            .scan(false, |in_entry, line| {
                if line.starts_with('[') {
                    *in_entry = line == ENTRY_GROUP;
                    return Some(None);
                }
                Some(in_entry.then_some(line))
            })
            .flatten()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim(), unescape(value.trim())))
            .fold(Self::default(), |mut entry, (key, value)| {
                match key {
                    "Type" => entry.application = value == "Application",
                    "Name" => entry.name = Some(value),
                    "Exec" => entry.exec = Some(value),
                    "TryExec" => entry.try_exec = Some(value),
                    "Icon" => entry.icon = Some(value),
                    "X-Flatpak" => entry.flatpak = Some(value),
                    "Hidden" => entry.hidden = value == "true",
                    "Categories" => {
                        entry.terminal = value.split(';').any(|c| c == "TerminalEmulator")
                    }
                    _ => {}
                }
                entry
            })
    }

    fn usable(&self, path: &[PathBuf]) -> bool {
        self.application
            && !self.hidden
            && self
                .exec
                .as_deref()
                .and_then(|exec| split(exec).into_iter().next())
                .is_some_and(|(exe, _)| program(path, &exe).is_some())
            && self
                .try_exec
                .as_deref()
                .is_none_or(|exe| program(path, exe).is_some())
    }
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match (c, c == '\\') {
            (_, true) => match chars.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            (c, false) => out.push(c),
        }
    }
    out
}

struct Words {
    words: Vec<String>,
    consumed: bool,
}

fn split(exec: &str) -> Vec<(String, bool)> {
    let mut words = Vec::new();
    let mut word: Option<(String, bool)> = None;
    let mut quote: Option<char> = None;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('"' | '\'', None) => {
                quote = Some(c);
                word.get_or_insert_with(Default::default).1 = true;
            }
            (c, Some(q)) if c == q => quote = None,
            ('\\', Some('"')) => {
                if let Some(next) = chars.next() {
                    word.get_or_insert_with(Default::default).0.push(next);
                }
            }
            (c, None) if c.is_whitespace() => words.extend(word.take()),
            (c, _) => word.get_or_insert_with(Default::default).0.push(c),
        }
    }
    words.extend(word);
    words
}

fn expand(words: &[(String, bool)], target: &str, entry: &Entry, path: &Path) -> Words {
    words.iter().fold(
        Words {
            words: Vec::new(),
            consumed: false,
        },
        |mut out, (word, quoted)| {
            match word.as_str() {
                "%i" if !quoted => out.words.extend(
                    entry
                        .icon
                        .iter()
                        .flat_map(|icon| ["--icon".to_string(), icon.clone()]),
                ),
                "%d" | "%D" | "%n" | "%N" | "%v" | "%m" if !quoted => {}
                _ => {
                    let (word, consumed) = inline(word, *quoted, target, entry, path);
                    out.consumed |= consumed;
                    out.words.push(word);
                }
            }
            out
        },
    )
}

// WHY: a field code inside quotes is invalid per the spec, and substituting it would splice the
// target into a shell string, so it is dropped and the target appended as its own argument.
fn inline(word: &str, quoted: bool, target: &str, entry: &Entry, path: &Path) -> (String, bool) {
    let mut out = String::with_capacity(word.len());
    let mut consumed = false;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match (chars.next(), quoted) {
            (Some('%'), _) => out.push('%'),
            (_, true) => {}
            (Some('f' | 'F' | 'u' | 'U'), false) => {
                out.push_str(target);
                consumed = true;
            }
            (Some('c'), false) => out.push_str(entry.name.as_deref().unwrap_or_default()),
            (Some('k'), false) => out.push_str(&path.to_string_lossy()),
            _ => {}
        }
    }
    (out, consumed)
}
