//! `useGoalAside` and `showGoalChecks`: the focused session's goal surfaces, the aside's Goal
//! view and the status bar's chip, and the rule that opens the aside on a running goal.

use gpui::{AppContext as _, Context, Entity, Subscription};

use super::Navigation;
use super::drawer::Drawer;
use crate::features::goals::aside::{GoalAside, GoalPick, Jump};
use crate::features::goals::session_goal::SessionGoal;
use crate::features::session::tab::SessionTab;
use crate::features::session::view::SessionView;
use crate::features::statusbar::GoalChip;
use crate::state::AsideView;

pub struct GoalWatch {
    pub source: Entity<SessionGoal>,
    pub aside: Entity<GoalAside>,
    pub chip: Entity<GoalChip>,
    _subscriptions: Vec<Subscription>,
}

impl Navigation {
    fn focused_session_view(&self, cx: &gpui::App) -> Option<Entity<SessionView>> {
        let view = self.active_view()?;
        SessionTab::of(&view)?.read(cx).view.clone()
    }

    fn goal_pick(&mut self, cx: &mut Context<Self>) -> Entity<GoalPick> {
        (self.goal_pick)
            .get_or_insert_with(|| cx.new(|_| GoalPick::default()))
            .clone()
    }

    /// Follows the focused session's goal; a new one may open the aside.
    pub(crate) fn follow_goal(&mut self, cx: &mut Context<Self>) {
        let source = (self.focused_session_view(cx)).and_then(|v| v.read(cx).goal_source(cx));
        if self.goal.as_ref().map(|w| &w.source) == source.as_ref() {
            return;
        }
        let pick = self.goal_pick(cx);
        self.goal = source.map(|source| {
            let aside = cx.new(|cx| GoalAside::new(source.clone(), pick, cx));
            let chip = cx.new(|cx| GoalChip::new(source.clone(), cx));
            let subscriptions = vec![
                cx.observe(&source, |this, _, cx| {
                    this.auto_open_goal(cx);
                    cx.notify();
                }),
                cx.subscribe(&aside, |this, _, jump: &Jump, cx| {
                    if let Some(view) = this.focused_session_view(cx) {
                        view.update(cx, |v, cx| v.jump_to_message(&jump.0, cx));
                    }
                }),
            ];
            GoalWatch {
                source,
                aside,
                chip,
                _subscriptions: subscriptions,
            }
        });
        self.auto_open_goal(cx);
    }

    /// `claimGoalAutoOpen`: once per goal id, for a running goal with no plan beside it and no
    /// view picked this run.
    fn auto_open_goal(&mut self, cx: &mut Context<Self>) {
        let running = (self.goal.as_ref())
            .and_then(|w| w.source.read(cx).goal(cx))
            .filter(|g| g.status == hyprlayer_models::GoalStatus::Running)
            .map(|g| g.id.clone());
        let Some(id) = running else {
            return;
        };
        if self.aside_view_chosen
            || crate::features::changes::plan_available(self, cx)
            || !self.goal_auto_opened.insert(id)
        {
            return;
        }
        self.state.aside_view = AsideView::Goal;
        self.reveal_aside();
        self.save();
        cx.notify();
    }

    /// The narrow window's Diff drawer, else the docked aside.
    fn reveal_aside(&mut self) {
        match self.narrow() {
            true => self.drawer = Some(Drawer::Diff),
            false => self.state.changes_hidden = false,
        }
    }

    /// `showGoalChecks`: the Goal view, on iteration `n`'s checks.
    pub fn show_goal_checks(&mut self, goal: &str, n: u32, cx: &mut Context<Self>) {
        self.goal_pick(cx).update(cx, |p, cx| {
            p.set(goal, n);
            cx.notify();
        });
        self.show_goal(cx);
    }

    pub(crate) fn show_goal(&mut self, cx: &mut Context<Self>) {
        self.state.aside_view = AsideView::Goal;
        self.aside_view_chosen = true;
        self.reveal_aside();
        self.save();
        cx.notify();
    }
}
