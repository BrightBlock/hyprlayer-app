use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::Sandbox;

pub const STOP_NOTE: &str = "The user stopped the previous request before it finished. Do not resume it on your own: do not finish it or run any command it asked for, unless the user's message in the next block asks you to continue or redo it. Act only on the next block.";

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

pub fn set_version(sandbox: &Sandbox, version: &str) {
    let dir = control_dir(sandbox);
    std::fs::create_dir_all(&dir).expect("create agy-control dir");
    std::fs::write(dir.join("version"), version).expect("write version");
}

pub fn arm_crash_before_load(sandbox: &Sandbox) {
    let dir = control_dir(sandbox);
    std::fs::create_dir_all(&dir).expect("create agy-control dir");
    std::fs::write(dir.join("crash-before-load"), "").expect("write crash-before-load");
}

pub fn loads(sandbox: &Sandbox) -> Vec<Value> {
    read_jsonl(&control_dir(sandbox).join("loads.jsonl"))
}

pub fn launches(sandbox: &Sandbox) -> Vec<Value> {
    read_jsonl(&control_dir(sandbox).join("launches.jsonl"))
}

pub fn requests(sandbox: &Sandbox) -> Vec<Value> {
    read_jsonl(&control_dir(sandbox).join("requests.jsonl"))
}

pub fn prompt_blocks(sandbox: &Sandbox) -> Vec<Vec<String>> {
    requests(sandbox)
        .iter()
        .filter(|req| req["method"] == "session/prompt")
        .filter_map(|req| req.pointer("/params/prompt").and_then(Value::as_array))
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block["text"].as_str().map(str::to_string))
                .collect()
        })
        .collect()
}

pub fn prompts(sandbox: &Sandbox) -> Vec<String> {
    prompt_blocks(sandbox)
        .into_iter()
        .filter_map(|mut blocks| blocks.pop())
        .collect()
}

pub fn taken_prompts(sandbox: &Sandbox) -> Vec<String> {
    read_jsonl(&control_dir(sandbox).join("prompts.jsonl"))
        .into_iter()
        .filter_map(|row| row["text"].as_str().map(str::to_string))
        .collect()
}

pub fn carried_out(sandbox: &Sandbox) -> Vec<Value> {
    read_jsonl(&control_dir(sandbox).join("carried-out.jsonl"))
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
