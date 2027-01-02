use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::Sandbox;

const DIR: &str = "launch-record";
const NOISE_ENV: &[&str] = &["_", "SHLVL", "OLDPWD", "__CF_USER_TEXT_ENCODING", "PWD"];
const FILE_FLAGS: &[&str] = &[
    "--settings",
    "--mcp-config",
    "--agents",
    "--append-system-prompt-file",
    "--add-dir",
];
const SECRET_VARS: &[(&str, &str)] = &[
    ("HYPRLAYER_AGENT_TOKEN", "$TOKEN"),
    ("OPENCODE_SERVER_PASSWORD", "$OPENCODE_PASSWORD"),
    ("ANTHROPIC_API_KEY", "$API_KEY"),
];

pub struct LaunchHandle {
    messages_path: PathBuf,
    secrets: Vec<(String, String)>,
}

impl LaunchHandle {
    pub fn record_message(&self, message: &Value) {
        let scrubbed = scrub_value(message, &self.secrets);
        append_locked(&self.messages_path, &scrubbed.to_string());
    }

    pub fn record_line(&self, line: &str) {
        let parsed = serde_json::from_str::<Value>(line).unwrap_or_else(|_| json!({ "raw": line }));
        self.record_message(&parsed);
    }
}

pub fn enable(sandbox: &Sandbox) {
    let dir = sandbox.root.join(DIR);
    fs::create_dir_all(&dir).expect("create launch-record dir");
    fs::write(dir.join("enabled"), "1\n").expect("write enabled marker");
    let mut baseline: BTreeMap<String, String> = sandbox
        .server_env()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string_lossy().into_owned()))
        .collect();
    #[cfg(unix)]
    merge_unix_login_baseline(&mut baseline);
    #[cfg(windows)]
    merge_windows_host_baseline(&mut baseline);
    fs::write(
        dir.join("server-env.json"),
        serde_json::to_vec_pretty(&baseline).expect("encode server-env"),
    )
    .expect("write server-env.json");
}

fn is_recorded_env_key(key: &str) -> bool {
    const RESERVED_PREFIXES: &[&str] = &[
        "HYPRLAYER_",
        "OPENCODE_",
        "CLAUDE_",
        "CODEX_",
        "AGY_",
        "ANTIGRAVITY_",
        "RUSTC_",
        "ANTHROPIC_",
        "OPENAI_",
        "GEMINI_",
        "GIT_",
    ];
    const RESERVED_EXACT: &[&str] = &[
        "TERM",
        "PATH",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
    ];
    let upper = key.to_ascii_uppercase();
    RESERVED_EXACT.contains(&upper.as_str())
        || RESERVED_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}

#[cfg(unix)]
fn merge_unix_login_baseline(baseline: &mut BTreeMap<String, String>) {
    let shell = baseline
        .get("SHELL")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("SHELL").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    let cmd = hyprlayer_core::process::login_shell::login_command(&shell, "env -0", false);
    let Ok(output) = std::process::Command::new(&cmd.program)
        .args(&cmd.args)
        .env_clear()
        .envs(baseline.iter())
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    for chunk in output.stdout.split(|b| *b == 0) {
        let Ok(entry) = std::str::from_utf8(chunk) else {
            continue;
        };
        let Some((key, val)) = entry.split_once('=') else {
            continue;
        };
        if is_recorded_env_key(key) {
            continue;
        }
        baseline
            .entry(key.to_string())
            .or_insert_with(|| val.to_string());
    }
}

#[cfg(windows)]
fn merge_windows_host_baseline(baseline: &mut BTreeMap<String, String>) {
    for (key, val) in std::env::vars() {
        if is_recorded_env_key(&key) {
            continue;
        }
        if baseline.keys().any(|k| k.eq_ignore_ascii_case(&key)) {
            continue;
        }
        baseline.insert(key, val);
    }
}

pub fn set_flag(sandbox: &Sandbox, name: &str, contents: &str) {
    let dir = sandbox.root.join(DIR);
    fs::create_dir_all(&dir).expect("create launch-record dir");
    fs::write(dir.join(name), contents).expect("write launch-record flag");
}

pub fn clear_flag(sandbox: &Sandbox, name: &str) {
    let _ = fs::remove_file(sandbox.root.join(DIR).join(name));
}

pub fn has_flag(sandbox_root: &Path, name: &str) -> bool {
    sandbox_root.join(DIR).join(name).is_file()
}

pub fn is_enabled(sandbox_root: &Path) -> bool {
    has_flag(sandbox_root, "enabled")
}

pub fn clear_records(sandbox: &Sandbox, provider: &str) {
    let dir = sandbox.root.join(DIR).join("records").join(provider);
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    let _ = fs::remove_file(sandbox.root.join(DIR).join("tokens.json"));
}

pub fn clear_http(sandbox: &Sandbox) {
    let _ = fs::remove_file(sandbox.root.join(DIR).join("opencode-http.jsonl"));
}

pub fn begin_launch(
    sandbox_root: &Path,
    provider: &str,
    args: &[String],
    codex_home: Option<&Path>,
) -> Option<LaunchHandle> {
    if !is_enabled(sandbox_root) {
        return None;
    }
    let records_dir = sandbox_root.join(DIR).join("records").join(provider);
    fs::create_dir_all(&records_dir).ok()?;
    let seq = next_seq(&records_dir);
    let baseline = read_baseline(sandbox_root);
    let secrets = collect_secrets(sandbox_root, args);
    let mut files = capture_files(sandbox_root, args);
    let env = capture_env(sandbox_root, &baseline, &secrets, &mut files);
    let scrubbed_args: Vec<String> = args.iter().map(|arg| scrub_text(arg, &secrets)).collect();
    let scrubbed_files: BTreeMap<String, Value> = files
        .into_iter()
        .map(|(k, v)| (scrub_text(&k, &secrets), scrub_value(&v, &secrets)))
        .collect();
    let mut record = Map::new();
    record.insert("argv".into(), json!(scrubbed_args));
    record.insert("env".into(), json!(env));
    if !scrubbed_files.is_empty() {
        record.insert("files".into(), json!(scrubbed_files));
    }
    if let Some(home) = codex_home {
        record.insert("codexHome".into(), capture_codex_home(home, &secrets));
    }
    let launch_path = records_dir.join(format!("{seq:04}.json"));
    let messages_path = records_dir.join(format!("{seq:04}.messages.jsonl"));
    let _ = fs::write(
        &launch_path,
        serde_json::to_vec_pretty(&Value::Object(record)).unwrap_or_default(),
    );
    Some(LaunchHandle {
        messages_path,
        secrets,
    })
}

pub fn record_http_request(sandbox_root: &Path, method: &str, path: &str, body: &Value) {
    if !is_enabled(sandbox_root) {
        return;
    }
    let secrets = collect_secrets(sandbox_root, &[]);
    let entry = json!({
        "method": method,
        "path": path,
        "body": scrub_value(body, &secrets),
    });
    append_locked(
        &sandbox_root.join(DIR).join("opencode-http.jsonl"),
        &entry.to_string(),
    );
}

pub fn read_launches(sandbox: &Sandbox, provider: &str) -> Vec<Value> {
    let dir = sandbox.root.join(DIR).join("records").join(provider);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            let raw = fs::read_to_string(&path).ok()?;
            let mut value: Value = serde_json::from_str(&raw).ok()?;
            let msg_path = path.with_extension("messages.jsonl");
            let messages: Vec<Value> = fs::read_to_string(&msg_path)
                .unwrap_or_default()
                .lines()
                .filter(|line| !line.trim().is_empty())
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            if !messages.is_empty()
                && let Some(obj) = value.as_object_mut()
            {
                obj.insert("messages".into(), json!(messages));
            }
            Some(value)
        })
        .collect()
}

pub fn read_http(sandbox: &Sandbox) -> Vec<Value> {
    fs::read_to_string(sandbox.root.join(DIR).join("opencode-http.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn next_seq(dir: &Path) -> u64 {
    let lock_path = dir.join("counter.lock");
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok();
    if let Some(ref f) = lock {
        let _ = f.lock();
    }
    let counter = dir.join("counter");
    let next = fs::read_to_string(&counter)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    let _ = fs::write(&counter, next.to_string());
    drop(lock);
    next
}

fn read_baseline(sandbox_root: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(sandbox_root.join(DIR).join("server-env.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn register_secret(sandbox_root: &Path, prefix: &str, value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let tokens_path = sandbox_root.join(DIR).join("tokens.json");
    let lock_path = sandbox_root.join(DIR).join("tokens.lock");
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok();
    if let Some(ref f) = lock {
        let _ = f.lock();
    }
    let mut map: BTreeMap<String, String> = fs::read_to_string(&tokens_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let placeholder = match map.get(value) {
        Some(existing) => existing.clone(),
        None => {
            let count = map.values().filter(|v| v.starts_with(prefix)).count() + 1;
            let next = if prefix == "$OPENCODE_PASSWORD" {
                prefix.to_string()
            } else {
                format!("{prefix}_{count}")
            };
            map.insert(value.to_string(), next.clone());
            let _ = fs::write(&tokens_path, serde_json::to_vec(&map).unwrap_or_default());
            next
        }
    };
    drop(lock);
    placeholder
}

fn collect_secrets(sandbox_root: &Path, args: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (var, prefix) in SECRET_VARS {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            let placeholder = register_secret(sandbox_root, prefix, &val);
            out.push((val, placeholder));
        }
    }
    for arg in args {
        if let Some(rest) = arg.split("HYPRLAYER_AGENT_TOKEN=").nth(1) {
            let token = rest
                .trim_start_matches(['"', '\''])
                .split(['"', '\'', ',', '}', ' ', '\n'])
                .next()
                .unwrap_or_default();
            if !token.is_empty() && !out.iter().any(|(v, _)| v == token) {
                let placeholder = register_secret(sandbox_root, "$TOKEN", token);
                out.push((token.to_string(), placeholder));
            }
        }
    }
    if let Ok(raw) = std::env::var("OPENCODE_CONFIG_CONTENT")
        && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
        && let Some(token) = parsed
            .pointer("/mcp/hyprlayer/environment/HYPRLAYER_AGENT_TOKEN")
            .and_then(Value::as_str)
        && !token.is_empty()
        && !out.iter().any(|(v, _)| v == token)
    {
        let placeholder = register_secret(sandbox_root, "$TOKEN", token);
        out.push((token.to_string(), placeholder));
    }
    out.sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
    out
}

fn capture_env(
    sandbox_root: &Path,
    baseline: &BTreeMap<String, String>,
    secrets: &[(String, String)],
    files: &mut BTreeMap<String, Value>,
) -> BTreeMap<String, String> {
    let mut diff = BTreeMap::new();
    let sandbox_bin = sandbox_root.join("bin").to_string_lossy().into_owned();
    for (key, value) in std::env::vars() {
        if NOISE_ENV.contains(&key.as_str()) {
            continue;
        }
        let matches_baseline = if cfg!(windows) {
            baseline
                .iter()
                .any(|(bk, bv)| bk.eq_ignore_ascii_case(&key) && bv == &value)
        } else {
            baseline.get(&key).is_some_and(|base| base == &value)
        };
        if matches_baseline {
            continue;
        }
        if key.eq_ignore_ascii_case("PATH") {
            let normalized = if value.contains(&sandbox_bin) {
                "$AUGMENTED_PATH".to_string()
            } else {
                scrub_text(&value, secrets)
            };
            diff.insert("PATH".to_string(), normalized);
            continue;
        }
        if key == "OPENCODE_CONFIG_CONTENT" {
            if let Ok(parsed) = serde_json::from_str::<Value>(&value) {
                if let Some(plugin) = parsed
                    .pointer("/plugins/0")
                    .or_else(|| parsed.pointer("/plugin/0"))
                    .and_then(Value::as_str)
                {
                    let dir = Path::new(plugin.trim_start_matches("file://"));
                    if dir.is_dir() {
                        collect_launch_dir(dir, files);
                    }
                }
                files.insert("env/OPENCODE_CONFIG_CONTENT.json".into(), parsed);
                diff.insert(key, "$CAPTURED_FILE".into());
                continue;
            }
        }
        diff.insert(key, scrub_text(&value, secrets));
    }
    diff
}

fn capture_files(sandbox_root: &Path, args: &[String]) -> BTreeMap<String, Value> {
    let mut files = BTreeMap::new();
    let mut launch_dirs = BTreeSet::new();
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        let matched = FILE_FLAGS.iter().find_map(|flag| {
            if arg == flag {
                args.get(idx + 1).map(|v| (*flag, v.as_str(), 2usize))
            } else {
                arg.strip_prefix(&format!("{flag}="))
                    .map(|v| (*flag, v, 1usize))
            }
        });
        if let Some((flag, val, step)) = matched {
            record_arg_target(flag, val, &mut files, &mut launch_dirs);
            idx += step;
            continue;
        }
        if let Some(dir) = find_launch_dir_in_text(arg, sandbox_root) {
            launch_dirs.insert(dir);
        }
        idx += 1;
    }
    for dir in launch_dirs {
        collect_launch_dir(&dir, &mut files);
    }
    files
}

fn record_arg_target(
    flag: &str,
    value: &str,
    files: &mut BTreeMap<String, Value>,
    launch_dirs: &mut BTreeSet<PathBuf>,
) {
    let path = Path::new(value);
    if let Some(launch_root) = ancestor_launch_dir(path) {
        launch_dirs.insert(launch_root);
        return;
    }
    if path.is_file() {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| flag.trim_start_matches('-').to_string());
        if name != "auth.json" {
            files.insert(format!("arg/{name}"), read_file_value(path));
        }
    } else if value.starts_with('{')
        && let Ok(parsed) = serde_json::from_str::<Value>(value)
    {
        files.insert(
            format!("inline/{}.json", flag.trim_start_matches('-')),
            parsed,
        );
    }
}

fn ancestor_launch_dir(path: &Path) -> Option<PathBuf> {
    let components: Vec<_> = path.components().collect();
    for i in 0..components.len() {
        if components[i].as_os_str() == "launch"
            && i > 0
            && components[i - 1].as_os_str() == "agent-control"
            && i + 1 < components.len()
        {
            let dir: PathBuf = components[..=i + 1].iter().collect();
            if dir.is_dir() {
                return Some(dir);
            }
        }
    }
    None
}

fn find_launch_dir_in_text(text: &str, sandbox_root: &Path) -> Option<PathBuf> {
    let marker = "agent-control";
    let at = text.find(marker)?;
    let prefix = &text[..at];
    let root_str = sandbox_root.to_string_lossy();
    let start = prefix.rfind(root_str.as_ref()).or_else(|| {
        let norm = root_str.replace('\\', "/");
        prefix.rfind(&norm)
    })?;
    let tail = &text[start..];
    let end = tail
        .find(['\'', '"', ' ', ',', '}', ']', '\n'])
        .unwrap_or(tail.len());
    let candidate = PathBuf::from(&tail[..end]);
    ancestor_launch_dir(&candidate)
}

fn collect_launch_dir(dir: &Path, files: &mut BTreeMap<String, Value>) {
    walk_dir(dir, dir, files);
}

fn walk_dir(root: &Path, current: &Path, files: &mut BTreeMap<String, Value>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() {
            if let Ok(target) = fs::read_link(&path) {
                files.insert(
                    format!("launch/{rel}"),
                    json!({ "symlink": target.to_string_lossy() }),
                );
            }
        } else if meta.is_dir() {
            walk_dir(root, &path, files);
        } else if path.file_name().is_none_or(|n| n != "auth.json") {
            files.insert(format!("launch/{rel}"), read_file_value(&path));
        }
    }
}

fn read_file_value(path: &Path) -> Value {
    let Ok(raw) = fs::read_to_string(path) else {
        return json!("<unreadable>");
    };
    if path.extension().is_some_and(|e| e == "json")
        && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
    {
        return parsed;
    }
    let lines: Vec<&str> = raw.lines().collect();
    json!(lines)
}

fn capture_codex_home(home: &Path, secrets: &[(String, String)]) -> Value {
    let mut entries: Vec<Value> = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let link = entry.file_type().is_ok_and(|k| k.is_symlink());
            let mut item = Map::new();
            item.insert("name".into(), json!(name));
            item.insert("link".into(), json!(link));
            if name == "config.toml"
                && !link
                && let Ok(raw) = fs::read_to_string(entry.path())
            {
                let lines: Vec<String> = raw.lines().map(|l| scrub_text(l, secrets)).collect();
                item.insert("content".into(), json!(lines));
            }
            Value::Object(item)
        })
        .collect();
    entries.sort_by_key(|v| v["name"].as_str().unwrap_or_default().to_string());
    json!({
        "path": scrub_text(&home.to_string_lossy(), secrets),
        "entries": entries,
    })
}

fn scrub_text(text: &str, secrets: &[(String, String)]) -> String {
    secrets
        .iter()
        .fold(text.to_string(), |acc, (val, rep)| acc.replace(val, rep))
}

fn scrub_value(value: &Value, secrets: &[(String, String)]) -> Value {
    match value {
        Value::String(s) => Value::String(scrub_text(s, secrets)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| scrub_value(v, secrets)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (scrub_text(k, secrets), scrub_value(v, secrets)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn append_locked(path: &Path, line: &str) {
    let lock_path = path.with_extension("lock");
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok();
    if let Some(ref f) = lock {
        let _ = f.lock();
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
    drop(lock);
}
