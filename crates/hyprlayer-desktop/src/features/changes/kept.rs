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

async fn read(client: Arc<RpcClient>, workstream: String) -> Reads {
    Reads {
        pr: client.workstream_pr_status(workstream.clone()).await.ok(),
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
        }
    }

    pub fn of(&self, workstream: &str) -> Reads {
        self.kept.get(workstream).cloned().unwrap_or_default()
    }

    pub fn keep(&mut self, workstream: &str, reads: Reads) {
        let reads = reads.or(self.of(workstream)).bounded();
        self.kept.insert(workstream.to_string(), reads);
    }

    pub fn retain(&mut self, live: &HashSet<String>) {
        self.kept.retain(|ws, _| live.contains(ws));
        self.wanted.retain(|ws| live.contains(ws));
        self.reading.take_if(|ws| !live.contains(ws));
    }

    pub fn warm(&mut self, workstreams: Vec<String>, cx: &mut Context<Self>) {
        let unread: Vec<String> = (workstreams.into_iter())
            .filter(|ws| !self.kept.contains_key(ws) && self.reading.as_ref() != Some(ws))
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
        let landed = self.io.spawn(read(client, ws.clone()));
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

    fn reread(&mut self, stale: impl Fn(&str) -> bool, cx: &mut Context<Self>) {
        let again: Vec<String> = (self.kept.iter_mut())
            .filter(|(ws, _)| stale(ws))
            .map(|(ws, reads)| {
                reads.pr = None;
                ws.clone()
            })
            .chain(self.reading.iter().filter(|ws| stale(ws)).cloned())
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
                    self.reading = None;
                }
                self.reread(|_| true, cx);
            }
            Notice::EventsMissed => self.reread(|_| true, cx),
            Notice::Runtime(event) => {
                if let RuntimeEvent::PrStatusChanged { workstream_id, .. } = event.as_ref() {
                    self.reread(|ws| ws == workstream_id, cx);
                }
            }
            Notice::Lost => {}
        }
    }
}
