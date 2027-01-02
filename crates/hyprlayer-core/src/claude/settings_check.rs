use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::agent_protections::{
    ProtectionPolicy, claude_rule_matches_tool, path_starts_with_os, push_unique_path,
    read_gitdir_file, resolve_git_common_dir, resolve_path_strict,
};
use crate::error::{CoreError, Result};

pub fn claude_protected_settings_paths(claude_config_dir: &Path, worktree: &Path) -> Vec<PathBuf> {
    let dir = resolve_path_strict(claude_config_dir);
    let wt = resolve_path_strict(worktree);
    let mut out = vec![
        dir.clone(),
        dir.join("settings.json"),
        dir.join("settings.local.json"),
        wt.join(".claude").join("settings.json"),
        wt.join(".claude").join("settings.local.json"),
    ];
    for managed in managed_claude_settings_paths() {
        out.push(resolve_path_strict(&managed));
    }
    out
}

fn managed_claude_settings_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from(
            "/Library/Application Support/ClaudeCode/managed-settings.json",
        )]
    }
    #[cfg(target_os = "linux")]
    {
        vec![PathBuf::from("/etc/claude-code/managed-settings.json")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

pub fn claude_settings_ask_or_deny_tool(
    claude_config_dir: Option<&Path>,
    cwd: &Path,
    managed_files: &[PathBuf],
    tool_name: &str,
) -> bool {
    let wt = resolve_path_strict(cwd);
    let mut paths = Vec::new();
    if let Some(dir) = claude_config_dir {
        push_unique_path(&mut paths, dir.join("settings.json"));
        push_unique_path(&mut paths, dir.join("settings.local.json"));
    }
    for managed in managed_files {
        push_unique_path(&mut paths, managed.clone());
        if let Some(parent) = managed.parent() {
            let drop_in_dir = parent.join("managed-settings.d");
            if let Some(drop_ins) = collect_managed_drop_in_files(&drop_in_dir) {
                for file in drop_ins {
                    push_unique_path(&mut paths, file);
                }
            } else {
                return true;
            }
        }
    }
    push_unique_path(&mut paths, wt.join(".claude").join("settings.json"));
    push_unique_path(&mut paths, wt.join(".claude").join("settings.local.json"));
    if let Some(repo_root) = find_git_root(&wt) {
        push_unique_path(&mut paths, repo_root.join(".claude").join("settings.json"));
        push_unique_path(
            &mut paths,
            repo_root.join(".claude").join("settings.local.json"),
        );
        if let Some(main_checkout) = linked_worktree_main_checkout(&repo_root) {
            push_unique_path(
                &mut paths,
                main_checkout.join(".claude").join("settings.json"),
            );
            push_unique_path(
                &mut paths,
                main_checkout.join(".claude").join("settings.local.json"),
            );
        }
    }
    paths
        .iter()
        .any(|path| claude_settings_file_asks_or_denies(path, tool_name))
}

fn collect_managed_drop_in_files(dir: &Path) -> Option<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut files = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return None;
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            files.push(path);
        }
    }
    files.sort();
    Some(files)
}

fn find_git_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
}

fn linked_worktree_main_checkout(repo_root: &Path) -> Option<PathBuf> {
    let dot_git = repo_root.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let git_dir = read_gitdir_file(&dot_git, repo_root)?;
    let common = resolve_git_common_dir(&git_dir)?;
    (common.file_name().and_then(|n| n.to_str()) == Some(".git"))
        .then(|| common.parent().map(Path::to_path_buf))
        .flatten()
}

fn claude_settings_file_asks_or_denies(path: &Path, tool_name: &str) -> bool {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return true;
    };
    let Some(root) = parsed.as_object() else {
        return true;
    };
    let Some(perm_val) = root.get("permissions").filter(|v| !v.is_null()) else {
        return false;
    };
    let Some(perms) = perm_val.as_object() else {
        return true;
    };
    for key in ["deny", "ask"] {
        let Some(val) = perms.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(entries) = val.as_array() else {
            return true;
        };
        if entries
            .iter()
            .filter_map(Value::as_str)
            .any(|rule| claude_rule_matches_tool(rule, tool_name))
        {
            return true;
        }
    }
    false
}

pub fn check_claude_sandbox_settings(
    claude_config_dir: &Path,
    worktree: &Path,
    policy: &ProtectionPolicy,
) -> Result<()> {
    if !policy.has_sandbox() {
        return Ok(());
    }
    let wt = resolve_path_strict(worktree);
    let user_settings = claude_config_dir.join("settings.json");
    check_one_claude_settings_file(&user_settings, &wt, policy, "Your Claude settings")?;
    for managed in managed_claude_settings_paths() {
        check_one_claude_settings_file(&managed, &wt, policy, "Managed Claude settings")?;
    }
    check_one_claude_settings_file(
        &wt.join(".claude").join("settings.json"),
        &wt,
        policy,
        "This project's .claude/settings.json",
    )?;
    check_one_claude_settings_file(
        &wt.join(".claude").join("settings.local.json"),
        &wt,
        policy,
        "This project's .claude/settings.local.json",
    )?;
    Ok(())
}

fn check_one_claude_settings_file(
    path: &Path,
    worktree: &Path,
    policy: &ProtectionPolicy,
    label: &str,
) -> Result<()> {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            return Err(CoreError::ChatAgentClaudeSettingsConflict {
                detail: format!("{label} could not be read, so this protected chat did not start."),
            });
        }
    };
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|_| CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} could not be parsed, so this protected chat did not start."),
        })?;
    let Some(root) = parsed.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} is not a JSON object, so this protected chat did not start."),
        });
    };
    if let Some(sandbox_val) = root.get("sandbox")
        && !sandbox_val.is_null()
    {
        let Some(sandbox) = sandbox_val.as_object() else {
            return Err(CoreError::ChatAgentClaudeSettingsConflict {
                detail: format!(
                    "{label} has a sandbox setting Hyprlayer doesn't recognize, so this protected chat did not start."
                ),
            });
        };
        check_sandbox_object(sandbox, policy, label)?;
    }
    if policy.confined
        && let Some(perm_val) = root.get("permissions")
        && !perm_val.is_null()
    {
        check_claude_permissions_for_confinement(perm_val, worktree, label)?;
    }
    Ok(())
}

fn check_claude_permissions_for_confinement(
    value: &Value,
    worktree: &Path,
    label: &str,
) -> Result<()> {
    let Some(perms) = value.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!(
                "{label} has a permissions setting Hyprlayer doesn't recognize, so this protected chat did not start."
            ),
        });
    };
    if let Some(add_dirs) = perms.get("additionalDirectories")
        && !is_empty_array(add_dirs)
    {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!(
                "{label} set permissions.additionalDirectories, which lets commands reach outside the worktree."
            ),
        });
    }
    if let Some(allow_val) = perms.get("allow")
        && !allow_val.is_null()
    {
        let Some(entries) = allow_val.as_array() else {
            return Err(CoreError::ChatAgentClaudeSettingsConflict {
                detail: format!(
                    "{label} set permissions.allow in a format Hyprlayer doesn't recognize."
                ),
            });
        };
        for entry in entries {
            let Some(rule) = entry.as_str() else {
                continue;
            };
            if claude_file_rule_opens_outside(rule, worktree) {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set permissions.allow rule \"{rule}\", which lets commands reach outside the worktree."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn claude_file_rule_opens_outside(rule: &str, worktree: &Path) -> bool {
    let trimmed = rule.trim();
    let Some((tool, rest)) = trimmed.split_once('(') else {
        return false;
    };
    let Some(arg) = rest.strip_suffix(')').map(str::trim) else {
        return false;
    };
    if !matches!(
        tool.trim(),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Read"
    ) || arg.is_empty()
    {
        return false;
    }
    if arg.starts_with('~') {
        return true;
    }
    let clean = arg
        .split(['*', '?'])
        .next()
        .unwrap_or(arg)
        .trim_end_matches('/');
    let resolved = if let Some(abs) = arg.strip_prefix("//") {
        let abs_clean = abs
            .split(['*', '?'])
            .next()
            .unwrap_or(abs)
            .trim_end_matches('/');
        resolve_path_strict(Path::new(&format!("/{abs_clean}")))
    } else if let Some(rel) = clean.strip_prefix('/') {
        resolve_path_strict(&worktree.join(rel))
    } else {
        resolve_path_strict(&worktree.join(clean))
    };
    !path_starts_with_os(&resolved, worktree)
}

fn check_sandbox_object(
    sandbox: &Map<String, Value>,
    policy: &ProtectionPolicy,
    label: &str,
) -> Result<()> {
    for (key, value) in sandbox {
        match key.as_str() {
            "enabled" => {
                if value.as_bool() == Some(false) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} turn the sandbox off."),
                    });
                }
            }
            "failIfUnavailable" => {
                if value.as_bool() == Some(false) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow commands to run without a sandbox."),
                    });
                }
            }
            "allowUnsandboxedCommands" => {
                if value.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow unsandboxed commands."),
                    });
                }
            }
            "autoAllowBashIfSandboxed" => {}
            "excludedCommands" => {
                if !is_empty_array(value) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} exclude commands from the sandbox."),
                    });
                }
            }
            "enableWeakerNestedSandbox" => {
                if value.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow a weaker sandbox."),
                    });
                }
            }
            "enableWeakerNetworkIsolation" => {
                if policy.network_off && value.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "network" => check_sandbox_network(value, policy, label)?,
            "filesystem" => check_sandbox_filesystem(value, policy, label)?,
            "credentials" => {}
            _ => {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set a sandbox option (\"{key}\") Hyprlayer doesn't recognize."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn check_sandbox_network(value: &Value, policy: &ProtectionPolicy, label: &str) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let Some(net) = value.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} set a sandbox network option Hyprlayer doesn't recognize."),
        });
    };
    for (key, val) in net {
        match key.as_str() {
            "allowedDomains" => {
                if policy.network_off && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "strictAllowlist" => {
                if policy.network_off && val.as_bool() == Some(false) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "allowLocalBinding" => {
                if policy.network_off && val.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "allowAllUnixSockets" => {
                if policy.has_sandbox() && val.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands reach local sockets."),
                    });
                }
            }
            "allowUnixSockets" => {
                if policy.has_sandbox() && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands reach local sockets."),
                    });
                }
            }
            "httpProxyPort" | "socksProxyPort" => {
                if policy.network_off && !val.is_null() {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} configure a sandbox network proxy."),
                    });
                }
            }
            "deniedDomains" => {}
            _ => {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set a sandbox network option (\"{key}\") Hyprlayer doesn't recognize."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn check_sandbox_filesystem(value: &Value, policy: &ProtectionPolicy, label: &str) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let Some(fs) = value.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} set a sandbox filesystem option Hyprlayer doesn't recognize."),
        });
    };
    for (key, val) in fs {
        match key.as_str() {
            "allowWrite" => {
                if policy.confined && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow commands to write outside the worktree."),
                    });
                }
            }
            "allowRead" => {
                if policy.confined && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow commands to read outside the worktree."),
                    });
                }
            }
            "denyWrite" | "denyRead" => {}
            _ => {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set a sandbox filesystem option (\"{key}\") Hyprlayer doesn't recognize."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn is_empty_array(val: &Value) -> bool {
    val.is_null() || val.as_array().is_some_and(Vec::is_empty)
}
