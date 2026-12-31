use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use gpui::{Context, Entity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::hosts::Target;
use hyprlayer_core::gitops::WorktreeGitStatus;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::pr::PrLookup;
use hyprlayer_models::WorkstreamDoc;

use crate::connection::{Connection, Notice};
use crate::io::Io;

const KEPT_FILES: usize = 2000;

#[derive(Clone, Default)]
pub struct Reads {
    pub pr: Option<PrLookup>,
    pub status: Option<WorktreeGitStatus>,
    pub docs: Option<Vec<WorkstreamDoc>>,
}

impl Reads {
    fn bounded(self) -> Self {
        let small = |s: &WorktreeGitStatus| s.staged.len() + s.unstaged.len() <= KEPT_FILES;
        Self {
            status: self.status.filter(small),
            ..self
        }
    }

    fn or(self, older: Self) -> Self {
        Self {
            pr: self.pr.or(older.pr),
            status: self.status.or(older.status),
            docs: self.docs.or(older.docs),
        }
    }
}

async fn read(client: Arc<RpcClient>, workstream: String, pr: bool) -> Reads {
    Reads {
        pr: match pr {
            true => client.workstream_pr_status(workstream.clone()).await.ok(),
            false => None,
        },
        status: client.worktree_git_status(workstream.clone()).await.ok(),
        docs: client.list_workstream_docs(workstream).await.ok(),
    }
}

pub struct KeptReads {
    connection: Entity<Connection>,
    io: Io,
    host: Target,
    kept: HashMap<String, Reads>,
    wanted: VecDeque<String>,
    reading: Option<String>,
    with_pr: HashSet<String>,
    unanswered: HashSet<String>,
}

impl KeptReads {
    pub fn new(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&connection, Self::on_notice).detach();
        let host = connection.read(cx).target().clone();
        Self {
            connection,
            io,
            host,
            kept: HashMap::new(),
            wanted: VecDeque::new(),
            reading: None,
            with_pr: HashSet::new(),
            unanswered: HashSet::new(),
        }
    }

    // WHY: the server answers only a PR it already found without a GitHub lookup.
    fn reads_pr(&self, workstream: &str) -> bool {
        self.with_pr.contains(workstream) && !self.unanswered.contains(workstream)
    }

    pub fn of(&self, workstream: &str) -> Reads {
        self.kept.get(workstream).cloned().unwrap_or_default()
    }

    pub fn keep(&mut self, workstream: &str, reads: Reads) {
        match &reads.pr {
            Some(PrLookup::Found { .. }) => self.unanswered.remove(workstream),
            Some(_) => self.unanswered.insert(workstream.to_string()),
            None => false,
        };
        let reads = reads.or(self.of(workstream)).bounded();
        self.kept.insert(workstream.to_string(), reads);
    }

    pub fn retain(&mut self, live: &HashSet<String>) {
        self.kept.retain(|ws, _| live.contains(ws));
        self.wanted.retain(|ws| live.contains(ws));
        self.with_pr.retain(|ws| live.contains(ws));
        self.unanswered.retain(|ws| live.contains(ws));
        self.reading.take_if(|ws| !live.contains(ws));
    }

    pub fn warm(&mut self, workstreams: Vec<(String, bool)>, cx: &mut Context<Self>) {
        for (ws, has_pr) in &workstreams {
            match has_pr {
                true => self.with_pr.insert(ws.clone()),
                false => self.with_pr.remove(ws),
            };
        }
        let unread: Vec<String> = (workstreams.into_iter())
            .map(|(ws, _)| ws)
            .filter(|ws| self.reading.as_ref() != Some(ws))
            .filter(|ws| {
                (self.kept.get(ws)).is_none_or(|kept| kept.pr.is_none() && self.reads_pr(ws))
            })
            .collect();
        self.want(unread, cx);
    }

    fn want(&mut self, workstreams: Vec<String>, cx: &mut Context<Self>) {
        for ws in workstreams {
            if !self.wanted.contains(&ws) {
                self.wanted.push_back(ws);
            }
        }
        self.next(cx);
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let Some(ws) = (self.reading.is_none())
            .then(|| self.wanted.pop_front())
            .flatten()
        else {
            return;
        };
        self.reading = Some(ws.clone());
        let landed = self.io.spawn(read(client, ws.clone(), self.reads_pr(&ws)));
        cx.spawn(async move |this, cx| {
            let reads = landed.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if this.reading.take_if(|reading| *reading == ws).is_some() {
                    this.keep(&ws, reads);
                }
                this.next(cx);
            });
        })
        .detach();
    }

    fn reread(&mut self, cx: &mut Context<Self>) {
        let again: Vec<String> = (self.kept.iter_mut())
            .map(|(ws, reads)| {
                reads.pr = None;
                ws.clone()
            })
            .chain(self.reading.clone())
            .collect();
        self.want(again, cx);
    }

    fn on_notice(&mut self, _: Entity<Connection>, notice: &Notice, cx: &mut Context<Self>) {
        match notice {
            Notice::Connected => {
                let host = self.connection.read(cx).target().clone();
                if std::mem::replace(&mut self.host, host) != self.host {
                    self.kept.clear();
                    self.wanted.clear();
                    self.with_pr.clear();
                    self.unanswered.clear();
                    self.reading = None;
                }
                self.reread(cx);
            }
            Notice::EventsMissed => self.reread(cx),
            Notice::Runtime(event) => {
                if let RuntimeEvent::PrStatusChanged { workstream_id, .. } = event.as_ref() {
                    let again = self.reads_pr(workstream_id);
                    let kept = (self.kept.get_mut(workstream_id)).map(|kept| kept.pr = None);
                    if again && (kept.is_some() || self.reading.as_ref() == Some(workstream_id)) {
                        self.want(vec![workstream_id.clone()], cx);
                    }
                }
            }
            Notice::Lost => {}
        }
    }
}
