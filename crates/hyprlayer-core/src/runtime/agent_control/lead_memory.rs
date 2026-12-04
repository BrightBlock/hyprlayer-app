//! The project's claude memory folder, which a Lead whose filesystem is read-only edits through here.

use std::io::{ErrorKind, Write};
use std::path::Path;

use hyprlayer_models::LeadMemoryRequest;
use serde_json::{json, Value};

use super::{blocking, denied, AgentControlService, AgentIdentity};
use crate::claude::memory::{self, INDEX_FILE};
use crate::error::{CoreError, Result};

impl AgentControlService<'_> {
    pub async fn lead_memory(
        &self,
        identity: &AgentIdentity,
        request: LeadMemoryRequest,
    ) -> Result<Value> {
        self.require_full(identity).await?;
        if !identity.lead {
            return Err(denied("project memory is available only to the Lead"));
        }
        let dir = self
            .write_scope_of(identity.caller.id(), &identity.project_path)
            .await?
            .memory_dir;
        let _one_editor = self
            .runtime
            .agent_spawn_locks
            .acquire(&format!("lead-memory:{}", identity.project_path))
            .await;
        blocking(move || apply(&dir, request)).await
    }
}

fn apply(dir: &Path, request: LeadMemoryRequest) -> Result<Value> {
    use LeadMemoryRequest::*;
    match request {
        List => {
            let index = read_file(&dir.join(INDEX_FILE))?.unwrap_or_default();
            let files: Vec<String> = memory::list_files(dir)
                .into_iter()
                .map(|file| file.name)
                .filter(|name| name != INDEX_FILE)
                .collect();
            Ok(json!({ "index": memory::bounded_index(&index), "files": files }))
        }
        Read { name } => existing(dir, &name).map(|content| json!({ "content": content })),
        Write { name, content } => {
            let entry = index_entry(&name, &content)?;
            std::fs::create_dir_all(dir)?;
            let path = memory_path(dir, &name)?;
            read_file(&path)?;
            replace_file(dir, &path, &content)?;
            update_index(dir, &name, Some(&entry))?;
            Ok(json!({ "name": name }))
        }
        Rename { name, new_name } => {
            let content = existing(dir, &name)?;
            let target = memory_path(dir, &new_name)?;
            if read_file(&target)?.is_some() {
                return Err(denied("the destination memory already exists"));
            }
            let entry = index_entry(&new_name, &content)?;
            replace_file(dir, &target, &content)?;
            update_index(dir, &name, Some(&entry))?;
            std::fs::remove_file(memory_path(dir, &name)?)?;
            Ok(json!({ "name": new_name }))
        }
        Delete { name } => {
            existing(dir, &name)?;
            update_index(dir, &name, None)?;
            std::fs::remove_file(memory_path(dir, &name)?)?;
            Ok(json!({ "name": name }))
        }
    }
}

/// A memory is a plainly named Markdown file directly in the folder.
fn memory_path(dir: &Path, name: &str) -> Result<std::path::PathBuf> {
    let plain = memory::is_memory_file_name(name)
        && !name.eq_ignore_ascii_case(INDEX_FILE)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c));
    match plain {
        true => Ok(dir.join(name)),
        false => Err(invalid(Path::new(name))),
    }
}

fn existing(dir: &Path, name: &str) -> Result<String> {
    let path = memory_path(dir, name)?;
    read_file(&path)?.ok_or_else(|| denied(&format!("there is no memory named {name}")))
}

/// `None` when absent; a link or anything but a file is refused, so nothing outside is reached.
fn read_file(path: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(std::fs::read_to_string(path)?)),
        Ok(_) => Err(invalid(path)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn replace_file(dir: &Path, path: &Path, text: &str) -> Result<()> {
    let temp = dir.join(format!(".hyprlayer-{}.tmp", uuid::Uuid::new_v4()));
    let written = std::fs::File::create_new(&temp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    Ok(written?)
}

/// The `MEMORY.md` line for a memory, from the frontmatter claude requires of it.
fn index_entry(name: &str, content: &str) -> Result<String> {
    let invalid = || {
        denied("a memory needs frontmatter with a name, a description and a metadata.type of user, feedback, project or reference")
    };
    let content = content.replace("\r\n", "\n");
    let header = content
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .and_then(|(header, _)| serde_yaml::from_str::<serde_yaml::Value>(header).ok())
        .ok_or_else(invalid)?;
    let text = |key: &str| {
        header[key]
            .as_str()
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)
    };
    let kind = header["metadata"]["type"]
        .as_str()
        .or_else(|| header["type"].as_str());
    if !matches!(kind, Some("user" | "feedback" | "project" | "reference")) {
        return Err(invalid());
    }
    let title = text("name")?.replace(['[', ']'], "");
    Ok(format!("- [{title}]({name}) — {}", text("description")?))
}

/// Puts `entry` where `name`'s line stood, or at the end; without one, drops the line.
fn update_index(dir: &Path, name: &str, entry: Option<&str>) -> Result<()> {
    let path = dir.join(INDEX_FILE);
    let old = read_file(&path)?.unwrap_or_default();
    // The line's first link is its own; a description may name another memory.
    let is_entry = |line: &&str| {
        line.trim_start()
            .strip_prefix("- [")
            .and_then(|rest| rest.split_once("]("))
            .and_then(|(_, target)| target.strip_prefix(name))
            .is_some_and(|after| after.starts_with(')'))
    };
    let at = old.lines().position(|line| is_entry(&line));
    let mut lines: Vec<&str> = old.lines().filter(|line| !is_entry(line)).collect();
    if let Some(entry) = entry {
        lines.insert(at.unwrap_or(lines.len()), entry);
    }
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    replace_file(dir, &path, &text)
}

fn invalid(path: &Path) -> CoreError {
    CoreError::InvalidPath {
        path: path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LeadMemoryRequest::{Delete, List, Read, Rename};

    const NOTE: &str =
        "---\nname: Test\ndescription: Shared note\nmetadata:\n  type: project\n---\nRemember this.\n";

    fn write(name: &str) -> LeadMemoryRequest {
        LeadMemoryRequest::Write {
            name: name.into(),
            content: NOTE.into(),
        }
    }

    fn index(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(INDEX_FILE)).unwrap()
    }

    #[test]
    fn the_index_follows_writes_renames_and_deletes_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("memory");
        assert_eq!(
            apply(&dir, List).unwrap(),
            json!({"index": "", "files": []})
        );
        apply(&dir, write("first.md")).unwrap();
        std::fs::write(
            dir.join(INDEX_FILE),
            format!("{}- [Kept](kept.md) — by hand\n", index(&dir)),
        )
        .unwrap();

        apply(
            &dir,
            Rename {
                name: "first.md".into(),
                new_name: "second.md".into(),
            },
        )
        .unwrap();
        assert_eq!(
            index(&dir),
            "- [Test](second.md) — Shared note\n- [Kept](kept.md) — by hand\n"
        );
        assert_eq!(
            apply(
                &dir,
                Read {
                    name: "second.md".into()
                }
            )
            .unwrap()["content"],
            NOTE
        );
        assert_eq!(apply(&dir, List).unwrap()["files"], json!(["second.md"]));

        apply(
            &dir,
            Delete {
                name: "second.md".into(),
            },
        )
        .unwrap();
        assert_eq!(index(&dir), "- [Kept](kept.md) — by hand\n");
        assert_eq!(apply(&dir, List).unwrap()["files"], json!([]));
    }

    #[test]
    fn a_description_naming_another_memory_keeps_its_line() {
        let temp = tempfile::tempdir().unwrap();
        let line = "- [Kept](kept.md) — see [gone](gone.md)\n";
        std::fs::write(temp.path().join(INDEX_FILE), line).unwrap();
        std::fs::write(temp.path().join("gone.md"), NOTE).unwrap();
        apply(
            temp.path(),
            Delete {
                name: "gone.md".into(),
            },
        )
        .unwrap();
        assert_eq!(index(temp.path()), line);
    }

    #[test]
    fn nothing_outside_the_folder_is_reached() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("memory");
        apply(&dir, write("note.md")).unwrap();
        for name in [
            "../out.md",
            "/etc/x.md",
            "a/b.md",
            "memory.md",
            ".h.md",
            "x.txt",
        ] {
            assert!(apply(&dir, write(name)).is_err(), "{name}");
        }
        #[cfg(unix)]
        {
            let outside = temp.path().join("outside.md");
            std::fs::write(&outside, "secret").unwrap();
            std::os::unix::fs::symlink(&outside, dir.join("link.md")).unwrap();
            assert!(apply(
                &dir,
                Read {
                    name: "link.md".into()
                }
            )
            .is_err());
            assert!(apply(&dir, write("link.md")).is_err());
            assert_eq!(std::fs::read_to_string(outside).unwrap(), "secret");
        }
        assert!(!temp.path().join("out.md").exists());
    }

    #[test]
    fn a_memory_without_claudes_frontmatter_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        for content in [
            "plain",
            "---\nname: a\n---\n",
            "---\nname: a\ndescription: b\n---\n",
        ] {
            let request = LeadMemoryRequest::Write {
                name: "n.md".into(),
                content: content.into(),
            };
            assert!(apply(temp.path(), request).is_err(), "{content:?}");
        }
        assert!(!temp.path().join("n.md").exists());
    }
}
