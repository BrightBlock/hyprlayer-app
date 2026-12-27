use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::Sandbox;

pub fn stage(sandbox: &Sandbox, exe: &str) -> PathBuf {
    sandbox.stage_binary("antigravity", Path::new(exe))
}

pub fn control_dir(sandbox: &Sandbox) -> PathBuf {
    sandbox.root.join("agy-control")
}

pub fn set_probe_mode(sandbox: &Sandbox, mode: &str) {
    let dir = control_dir(sandbox);
    std::fs::create_dir_all(&dir).expect("create agy-control dir");
    std::fs::write(dir.join("probe-mode"), mode).expect("write probe-mode");
}

pub fn launches(sandbox: &Sandbox) -> Vec<Value> {
    read_jsonl(&control_dir(sandbox).join("launches.jsonl"))
}

pub fn requests(sandbox: &Sandbox) -> Vec<Value> {
    read_jsonl(&control_dir(sandbox).join("requests.jsonl"))
}

pub fn prompts(sandbox: &Sandbox) -> Vec<String> {
    requests(sandbox)
        .iter()
        .filter(|req| req["method"] == "session/prompt")
        .filter_map(|req| {
            req.pointer("/params/prompt/0/text")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

pub fn release_command(sandbox: &Sandbox) {
    std::fs::write(control_dir(sandbox).join("release-command"), "").expect("release command");
}

pub fn release_writing(sandbox: &Sandbox) {
    std::fs::write(control_dir(sandbox).join("release-writing"), "").expect("release writing");
}

pub fn cleaned(sandbox: &Sandbox) -> Vec<String> {
    std::fs::read_to_string(control_dir(sandbox).join("cleaned.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str::<String>(line).unwrap_or_else(|_| line.to_string()))
        .collect()
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}
