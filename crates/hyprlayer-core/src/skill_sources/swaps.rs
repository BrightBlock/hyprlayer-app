use std::path::{Path, PathBuf};

use hyprlayer_models::SkillTarget;

use super::layout::remove_any;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Link,
    Copy,
}

#[derive(Debug)]
pub struct Swap {
    record: PathBuf,
    kind: Kind,
    pub tmp: PathBuf,
    pub old: PathBuf,
}

fn beside(link: &Path, kind: &str, id: uuid::Uuid) -> PathBuf {
    let name = link.file_name().unwrap_or_default().to_string_lossy();
    link.with_file_name(format!(".{name}.{kind}-{id}"))
}

// WHY: a swap is recorded before anything lands beside the link, and the sweep acts only on recorded
// ids, so no file of the person's with a lookalike name is ever taken for a leftover.
pub fn begin(
    journal: &Path,
    kind: Kind,
    side: SkillTarget,
    folder: &str,
    link: &Path,
) -> std::io::Result<Swap> {
    let id = uuid::Uuid::new_v4();
    std::fs::create_dir_all(journal)?;
    let record = journal.join(id.to_string());
    let text = match kind {
        Kind::Link => format!("{} {folder}", side.as_str()),
        Kind::Copy => format!("{} {folder} copy", side.as_str()),
    };
    std::fs::write(&record, text)?;
    Ok(Swap {
        record,
        kind,
        tmp: beside(link, "tmp", id),
        old: beside(link, "old", id),
    })
}

fn parse(text: &str) -> Option<(SkillTarget, &str, Kind)> {
    let mut words = text.split(' ');
    let side = SkillTarget::parse(words.next()?)?;
    let folder = words
        .next()
        .filter(|f| crate::skills::is_valid_skill_name(f))?;
    let kind = match words.next() {
        None => Kind::Link,
        Some("copy") => Kind::Copy,
        Some(_) => return None,
    };
    words.next().is_none().then_some((side, folder, kind))
}

fn is(path: &Path, f: fn(&std::fs::Metadata) -> bool) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| f(&m))
}

pub fn remove_symlink(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
}

impl Swap {
    fn tmp_left(&self) -> bool {
        match self.kind {
            Kind::Link => is(&self.tmp, |m| m.file_type().is_symlink()),
            Kind::Copy => is(&self.tmp, |_| true),
        }
    }

    fn old_left(&self) -> bool {
        match self.kind {
            Kind::Link => is(&self.old, std::fs::Metadata::is_file),
            Kind::Copy => is(&self.old, |_| true),
        }
    }

    pub fn settle(&self) {
        if !self.tmp_left() && !self.old_left() {
            let _ = std::fs::remove_file(&self.record);
            if let Some(journal) = self.record.parent() {
                let _ = std::fs::remove_dir(journal);
            }
        }
    }

    // WHY: a set-aside stub goes back only while its swap's temp link is still there and the link path is
    // empty, the one state in which the symlink never moved in; the temp link stays until the stub is back,
    // so a failed put-back is tried again by the next sweep.
    fn clear(&self, link: &Path) {
        match self.kind {
            Kind::Link => {
                let tmp_link = self.tmp_left();
                if self.old_left() {
                    if tmp_link && std::fs::symlink_metadata(link).is_err() {
                        if std::fs::rename(&self.old, link).is_err() {
                            return;
                        }
                    } else {
                        let _ = std::fs::remove_file(&self.old);
                    }
                }
                if tmp_link {
                    let _ = remove_symlink(&self.tmp);
                }
            }
            Kind::Copy => {
                if self.old_left() {
                    remove_any(&self.old);
                }
                if self.tmp_left() {
                    remove_any(&self.tmp);
                }
            }
        }
    }
}

pub fn sweep(journal: &Path, link_path: impl Fn(SkillTarget, &str) -> PathBuf) {
    let Ok(records) = std::fs::read_dir(journal) else {
        return;
    };
    for record in records.flatten() {
        let path = record.path();
        let swap = record
            .file_name()
            .to_str()
            .and_then(|name| uuid::Uuid::parse_str(name).ok())
            .zip(std::fs::read_to_string(&path).ok())
            .and_then(|(id, text)| {
                let (side, folder, kind) = parse(text.trim())?;
                let link = link_path(side, folder);
                Some((
                    Swap {
                        record: path.clone(),
                        kind,
                        tmp: beside(&link, "tmp", id),
                        old: beside(&link, "old", id),
                    },
                    link,
                ))
            });
        match swap {
            Some((swap, link)) => {
                swap.clear(&link);
                swap.settle();
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    let _ = std::fs::remove_dir(journal);
}
