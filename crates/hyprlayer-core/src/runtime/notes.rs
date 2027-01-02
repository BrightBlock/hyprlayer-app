use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::Notify;

use crate::config::{BackendConfig, EffectiveConfig};
use crate::error::{CoreError, Result};
use crate::hyprcli::HyprCli;
use crate::process::RunHold;
use crate::process::binaries::BinaryKind;
use crate::store::Db;
use crate::thoughts_repo;
use crate::worktree::notes_guard::Git;
use crate::worktree::thoughts_links::{self, LinkStatus, Upkeep};

use super::HyprlayerRuntime;
use super::shutdown::TrackedTask;
use super::workstreams::blocking;

#[derive(Default)]
pub(super) struct NotesWatch {
    due: Notify,
    exposed: Mutex<Vec<Exposed>>,
}

struct Exposed {
    project: String,
    checkout: PathBuf,
    why: CoreError,
}

// WHY: wiped links come back only where `mapped_as` is in the config, never in a worktree that had none.
struct Checkout {
    path: PathBuf,
    project: String,
    mapped_as: String,
    workstream: Option<String>,
}

pub(super) fn spawn_worker(runtime: &Arc<HyprlayerRuntime>) -> TrackedTask {
    let watch = runtime.watchers.notes.clone();
    let runtime = Arc::downgrade(runtime);
    TrackedTask::spawn(async move |stop| {
        while cfg!(windows) {
            {
                let Some(runtime) = runtime.upgrade() else {
                    return;
                };
                tokio::select! {
                    looked = runtime.look_after_all_notes() => {
                        if let Err(e) = looked {
                            tracing::warn!("the notes links weren't checked: {e}");
                        }
                    }
                    _ = stop.notified() => return,
                }
            }
            tokio::select! {
                _ = watch.due.notified() => {}
                _ = stop.notified() => return,
            }
        }
    })
}

impl HyprlayerRuntime {
    pub(super) fn notes_due(&self) {
        self.watchers.notes.due.notify_one();
    }

    pub(super) fn exposed_notes(&self, project: &str) -> Option<(String, Option<String>)> {
        let exposed = self.watchers.notes.exposed.lock();
        let exposed = exposed.unwrap_or_else(PoisonError::into_inner);
        let mine = |at: &&Exposed| at.project == project;
        exposed.iter().find(mine).map(|at| {
            let folder = at.checkout.file_name().unwrap_or_default().display();
            let detail = match at.checkout == Path::new(project) {
                true => at.why.to_string(),
                false => format!("{folder}: {}", at.why),
            };
            (detail, at.why.remedy())
        })
    }

    pub(super) async fn init_notes(
        &self,
        checkout: &Path,
        effective: &EffectiveConfig,
        mapped: &str,
    ) -> Result<bool> {
        self.init_notes_inner(checkout, effective, mapped, None)
            .await
    }

    pub(super) async fn init_notes_with_hold(
        &self,
        checkout: &Path,
        effective: &EffectiveConfig,
        mapped: &str,
        config_hold: Arc<dyn RunHold>,
    ) -> Result<bool> {
        self.init_notes_inner(checkout, effective, mapped, Some(config_hold))
            .await
    }

    async fn init_notes_inner(
        &self,
        checkout: &Path,
        effective: &EffectiveConfig,
        mapped: &str,
        config_hold: Option<Arc<dyn RunHold>>,
    ) -> Result<bool> {
        let (at, home, dir) = (
            effective.clone(),
            self.environment.home_dir.clone(),
            checkout.to_path_buf(),
        );
        let layout = blocking(move || {
            let layout = thoughts_links::inspect_thoughts(&dir, &at, &home)?;
            if !matches!(layout, thoughts_links::ThoughtsLayout::Normal) {
                return Ok(layout);
            }
            if at.backend.kind().uses_filesystem() {
                if thoughts_links::same_thoughts_root(&dir, &at, &home)
                    || thoughts_links::has_foreign_thoughts_entries(&dir)
                {
                    return Ok(thoughts_links::ThoughtsLayout::OwnLink);
                }
            } else if dir.join(crate::worktree::THOUGHTS_DIR).exists() {
                return Ok(thoughts_links::ThoughtsLayout::OwnLink);
            }
            thoughts_links::refuse_missing_notes(&at, &home)?;
            if let BackendConfig::Git(git) = &at.backend
                && let Some(notes) = at.backend.thoughts_root(&home)
            {
                thoughts_repo::refuse_foreign(&notes, &git.repos_dir, &git.global_dir, false)?;
            }
            Ok(thoughts_links::ThoughtsLayout::Normal)
        })
        .await?;
        match layout {
            thoughts_links::ThoughtsLayout::OwnLink => return Ok(false),
            thoughts_links::ThoughtsLayout::Blocked(_) => {
                return Err(CoreError::NotesInTheWay {
                    path: checkout.join(crate::worktree::THOUGHTS_DIR),
                });
            }
            thoughts_links::ThoughtsLayout::Normal => {}
        }
        let cli = HyprCli::new(&self.binaries);
        match config_hold {
            Some(hold) => {
                cli.thoughts_init_with_hold(
                    checkout,
                    mapped,
                    effective.profile_name.as_deref(),
                    hold,
                )
                .await?;
            }
            None => {
                cli.thoughts_init(checkout, mapped, effective.profile_name.as_deref())
                    .await?;
            }
        }
        Ok(true)
    }

    pub(super) async fn link_notes(
        &self,
        checkout: &Path,
        effective: &EffectiveConfig,
    ) -> Result<LinkStatus> {
        let git = self.git().await;
        self.with_links(checkout, effective, git, thoughts_links::provision_thoughts)
            .await
    }

    pub(super) async fn look_after_notes(
        &self,
        checkout: &Path,
        effective: &EffectiveConfig,
    ) -> Result<()> {
        let git = self.git().await;
        self.with_links(checkout, effective, git, thoughts_links::look_after)
            .await
    }

    async fn git(&self) -> Option<Git> {
        match cfg!(windows) {
            true => self.binaries.found(BinaryKind::Git).await,
            false => None,
        }
        .map(|(program, version)| Git { program, version })
    }

    async fn with_links<T: Send + 'static>(
        &self,
        checkout: &Path,
        effective: &EffectiveConfig,
        git: Option<Git>,
        run: fn(&Path, &EffectiveConfig, &Path, Upkeep) -> Result<T>,
    ) -> Result<T> {
        let idle = cfg!(windows) && !self.busy_checkouts().await?.contains(&full(checkout));
        let upkeep = Upkeep { git, idle };
        let (checkout, effective) = (checkout.to_path_buf(), effective.clone());
        let home = self.environment.home_dir.clone();
        blocking(move || run(&checkout, &effective, &home, upkeep)).await
    }

    async fn busy_checkouts(&self) -> Result<HashSet<PathBuf>> {
        let terminals = self.terminals.all().await;
        let mut busy: HashSet<String> = terminals
            .iter()
            .map(|terminal| terminal.workstream_id.clone())
            .chain(self.scripts.running_ids().await)
            .collect();
        let live = self.session_registry.process_ids().await;
        let db = self.db.clone();
        blocking(move || {
            for id in live {
                busy.extend(db.get_session(&id)?.map(|session| session.workstream_id));
            }
            Ok(db
                .list_active_workstreams()?
                .into_iter()
                .filter(|item| busy.contains(&item.id))
                .map(|item| full(Path::new(&item.worktree_path)))
                .collect())
        })
        .await
    }

    async fn look_after_all_notes(&self) -> Result<()> {
        let loaded = self.config.load().await?;
        let Some(thoughts) = loaded.config.thoughts.as_ref() else {
            return Ok(());
        };
        let mapped: Vec<String> = thoughts.repo_mappings.keys().cloned().collect();
        let db = self.db.clone();
        let git = self.git().await;
        let mut exposed = Vec::new();
        for checkout in blocking(move || known_checkouts(&db, mapped)).await? {
            let effective = thoughts.effective_config_for(&checkout.mapped_as);
            // WHY: a first read takes seconds in a large repo, and the lock below holds up a create or an archive.
            let unread = checkout.path.clone();
            blocking(move || {
                thoughts_links::read_history(&unread);
                Ok(())
            })
            .await?;
            let _held = match &checkout.workstream {
                Some(id) => self.workstream_locks.lock_pair(&checkout.project, id).await,
                None => self.workstream_locks.lock_project(&checkout.project).await,
            };
            let look = thoughts_links::look_after;
            if let Err(why) = self
                .with_links(&checkout.path, &effective, git.clone(), look)
                .await
            {
                exposed.push(Exposed {
                    project: checkout.project,
                    checkout: checkout.path,
                    why,
                });
            }
        }
        let known = self.watchers.notes.exposed.lock();
        let mut known = known.unwrap_or_else(PoisonError::into_inner);
        let told = |at: &Exposed| {
            known.iter().any(|before| {
                before.checkout == at.checkout && before.why.to_string() == at.why.to_string()
            })
        };
        for at in exposed.iter().filter(|at| !told(at)) {
            tracing::warn!("notes linked in {}: {}", at.checkout.display(), at.why);
        }
        *known = exposed;
        Ok(())
    }
}

fn full(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn known_checkouts(db: &Db, mapped: Vec<String>) -> Result<Vec<Checkout>> {
    let mut known: BTreeMap<PathBuf, Checkout> = BTreeMap::new();
    for project in db.list_projects()? {
        if project.source.is_git() {
            let of_project = |path: PathBuf| {
                let checkout = Checkout {
                    mapped_as: path.display().to_string(),
                    path,
                    project: project.path.clone(),
                    workstream: None,
                };
                (full(&checkout.path), checkout)
            };
            let path = Path::new(&project.path);
            let worktrees = crate::gitops::worktree_paths(path);
            known.extend(worktrees.into_iter().map(of_project));
            known.extend([of_project(path.to_path_buf())]);
        }
    }
    // WHY: git spells a worktree's path its own way, and the config is looked up by the CLI's spelling.
    for path in mapped {
        known
            .entry(full(Path::new(&path)))
            .and_modify(|checkout| checkout.mapped_as = path.clone())
            .or_insert_with(|| Checkout {
                path: path.clone().into(),
                project: path.clone(),
                mapped_as: path,
                workstream: None,
            });
    }
    for item in db.list_active_workstreams()? {
        if !item.is_folder() {
            let checkout = Checkout {
                mapped_as: match item.app_owns_worktree() {
                    true => item.project_path.clone(),
                    false => item.worktree_path.clone(),
                },
                path: item.worktree_path.into(),
                project: item.project_path,
                workstream: Some(item.id),
            };
            known.insert(full(&checkout.path), checkout);
        }
    }
    known.retain(|_, checkout| checkout.path.is_dir());
    Ok(known.into_values().collect())
}
