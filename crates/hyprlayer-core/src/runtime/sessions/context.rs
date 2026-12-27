use std::sync::Weak;

use hyprlayer_models::{ContextBreakdown, SessionContext, SessionEvent};

use crate::agent::{AgentDriver, ContextReply};
use crate::store::MeasuredContext;

const MISSES_MAX: u8 = 3;

pub(crate) type LaunchId = u64;

struct InFlight {
    reply: ContextReply,
    seq: i64,
    outdated: bool,
}

#[derive(Default)]
pub(super) struct ContextMeter {
    launch: LaunchId,
    driver: Option<Weak<dyn AgentDriver>>,
    last_call: Option<u32>,
    in_flight: Option<InFlight>,
    again: bool,
    misses: u8,
    held: Option<SessionContext>,
    before_rewind: Option<MeasuredContext>,
}

impl ContextMeter {
    pub(super) fn holding(held: Option<SessionContext>) -> Self {
        Self {
            held,
            ..Self::default()
        }
    }

    pub(super) fn held(&self) -> Option<SessionContext> {
        self.held
    }

    pub(super) fn asking(&self) -> bool {
        self.in_flight.is_some()
    }

    pub(super) fn launched(&mut self, driver: Weak<dyn AgentDriver>) -> LaunchId {
        self.release();
        self.held = (self.held).filter(|_| driver.upgrade().is_some_and(|d| d.reports_context()));
        self.driver = Some(driver);
        self.launch += 1;
        self.misses = 0;
        self.before_rewind = None;
        self.launch
    }

    fn release(&mut self) {
        if self.in_flight.take().is_some() {
            self.held = None;
        }
        self.driver = None;
        self.again = false;
        self.last_call = None;
    }

    pub(super) fn heard(&mut self, event: &SessionEvent, from: Option<LaunchId>, seq: i64) {
        // WHY: a relaunch can overtake events its old process left queued, which the new claude can't answer for.
        let current = from == Some(self.launch);
        match event {
            SessionEvent::Usage { .. } | SessionEvent::TurnDone { .. } if !current => {
                self.held = None;
            }
            // WHY: claude repeats a call's usage on each of its reply's blocks.
            SessionEvent::Usage { context_tokens, .. }
                if self.last_call != Some(*context_tokens) =>
            {
                self.last_call = Some(*context_tokens);
                self.measure(seq);
            }
            SessionEvent::TurnDone { .. } => self.measure_anew(seq),
            SessionEvent::Exited { .. } if current => self.release(),
            _ => {}
        }
    }

    pub(super) fn measure_anew(&mut self, seq: i64) {
        self.misses = 0;
        self.measure(seq);
    }

    // WHY: before its first call a claude process reports a window it then changes.
    fn measure(&mut self, seq: i64) {
        if self.last_call.is_none() {
            return;
        }
        if self.asking() {
            self.again = true;
            return;
        }
        self.in_flight = (self.driver.as_ref())
            .filter(|_| self.misses < MISSES_MAX)
            .and_then(Weak::upgrade)
            .and_then(|driver| driver.context_usage())
            .map(|reply| InFlight {
                reply,
                seq,
                outdated: false,
            });
        if !self.asking() {
            self.held = None;
        }
    }

    pub(super) async fn reply(&mut self) -> Option<ContextBreakdown> {
        match &mut self.in_flight {
            Some(asked) => asked.reply.as_mut().await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn settle(
        &mut self,
        answer: Option<ContextBreakdown>,
        logged: i64,
    ) -> Option<MeasuredContext> {
        let asked = self.in_flight.take()?;
        self.misses = match answer {
            Some(_) => 0,
            None => self.misses + 1,
        };
        let answer = answer.filter(|_| !asked.outdated);
        self.held = answer.as_ref().map(ContextBreakdown::context);
        let again = std::mem::take(&mut self.again);
        if again || asked.outdated {
            self.measure(logged);
        }
        self.held.and(answer).map(|breakdown| MeasuredContext {
            breakdown,
            seq: if again { asked.seq } else { logged },
        })
    }

    pub(super) fn forget(&mut self) {
        self.outdate();
        self.last_call = None;
    }

    fn outdate(&mut self) {
        self.held = None;
        if let Some(asked) = &mut self.in_flight {
            asked.outdated = true;
        }
    }

    pub(super) fn rewound(&mut self, before: Option<MeasuredContext>, live: bool, logged: i64) {
        self.outdate();
        self.before_rewind = before;
        match live {
            true => self.measure(logged),
            false => self.release(),
        }
    }

    pub(super) fn restore(&mut self) -> Option<MeasuredContext> {
        let before = self.before_rewind.take();
        self.held = before.as_ref().map(|before| before.breakdown.context());
        before
    }
}
