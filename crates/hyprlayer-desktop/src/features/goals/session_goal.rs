//! `useSessionGoal`: a session's newest goal, live or ended, and its detail. Every surface of a
//! session (the card, dividers, strips, aside and chip) reads this one.

use std::sync::Arc;

use gpui::{App, Context, Entity, Subscription};
use hyprlayer_client::client::RpcClient;
use hyprlayer_models::{Goal, GoalDetail, GoalIteration};

use crate::events::Topic;
use crate::query::{fetch, Query};
use crate::services::Services;

type DetailQuery = Entity<Query<String, GoalDetail>>;

pub struct SessionGoal {
    pub services: Services,
    pub workstream: String,
    pub project: String,
    pub session: String,
    goals: Entity<Query<String, Vec<Goal>>>,
    detail: Option<(String, DetailQuery, Subscription)>,
    _goals: Subscription,
}

impl SessionGoal {
    pub fn new(
        services: Services,
        workstream: String,
        project: String,
        session: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let goals = services.scoped_query(
            workstream.clone(),
            &[Topic::Goals],
            crate::events::for_workstream(workstream.clone()),
            fetch(
                |c: Arc<RpcClient>, ws: String| async move { c.list_goals(Some(ws), false).await },
            ),
            cx,
        );
        let observed = cx.observe(&goals, |this, _, cx| this.follow(cx));
        Self {
            services,
            workstream,
            project,
            session,
            goals,
            detail: None,
            _goals: observed,
        }
    }

    /// `useSessionGoalRow`.
    pub fn goal<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.goals
            .read(cx)
            .last()?
            .iter()
            .find(|g| g.session_id == self.session)
    }

    /// The goal's detail, once it is this goal's.
    pub fn detail<'a>(&self, cx: &'a App) -> Option<&'a GoalDetail> {
        let id = self.goal(cx)?.id.as_str();
        let (_, query, _) = self.detail.as_ref()?;
        query.read(cx).last().filter(|d| d.goal.id == id)
    }

    pub fn iterations<'a>(&self, cx: &'a App) -> &'a [GoalIteration] {
        self.detail(cx).map_or(&[], |d| d.iterations.as_slice())
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let id = self.goal(cx).map(|g| g.id.clone());
        if self.detail.as_ref().map(|(d, _, _)| d) != id.as_ref() {
            self.detail = id.map(|id| {
                let query = self.services.scoped_query(
                    id.clone(),
                    &[Topic::Goals],
                    crate::events::for_goal(id.clone()),
                    fetch(|c: Arc<RpcClient>, id: String| async move { c.get_goal(id).await }),
                    cx,
                );
                let observed = cx.observe(&query, |_, _, cx| cx.notify());
                (id, query, observed)
            });
        }
        cx.notify();
    }
}
