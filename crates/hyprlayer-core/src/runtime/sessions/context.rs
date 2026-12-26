use std::sync::Weak;

use hyprlayer_models::{ContextBreakdown, SessionContext, SessionEvent};

use crate::agent::{AgentDriver, ContextReply};

const MISSES_MAX: u8 = 3;

struct InFlight {
    reply: ContextReply,
    outdated: bool,
}

#[derive(Default)]
pub(super) struct ContextMeter {
    driver: Option<Weak<dyn AgentDriver>>,
    last_call: Option<u32>,
    in_flight: Option<InFlight>,
    again: bool,
    misses: u8,
    held: Option<SessionContext>,
    before_rewind: Option<ContextBreakdown>,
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

    pub(super) fn launched(&mut self, driver: Weak<dyn AgentDriver>) {
        self.release();
        self.driver = Some(driver);
        self.misses = 0;
        self.before_rewind = None;
    }

    // WHY: a relaunch's driver can arrive before the old process's exit, so the driver stays.
    fn release(&mut self) {
        self.in_flight = None;
        self.again = false;
        self.last_call = None;
    }

    pub(super) fn heard(&mut self, event: &SessionEvent) {
        match event {
            // WHY: claude repeats a call's usage on each of its reply's blocks.
            SessionEvent::Usage { context_tokens, .. }
                if self.last_call != Some(*context_tokens) =>
            {
                self.last_call = Some(*context_tokens);
                self.ask();
            }
            SessionEvent::TurnDone { .. } => self.ask(),
            SessionEvent::Exited { .. } => self.release(),
            _ => {}
        }
    }

    // WHY: before its first call a claude process reports a window it then changes.
    pub(super) fn ask(&mut self) {
        if self.last_call.is_none() || self.misses >= MISSES_MAX {
            return;
        }
        if self.asking() {
            self.again = true;
            return;
        }
        self.in_flight = self
            .driver
            .as_ref()
            .and_then(Weak::upgrade)
            .and_then(|driver| driver.context_usage())
            .map(|reply| InFlight {
                reply,
                outdated: false,
            });
    }

    pub(super) async fn reply(&mut self) -> Option<ContextBreakdown> {
        match &mut self.in_flight {
            Some(asked) => asked.reply.as_mut().await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn settle(&mut self, answer: Option<ContextBreakdown>) -> Option<ContextBreakdown> {
        let outdated = self.in_flight.take().is_some_and(|asked| asked.outdated);
        self.misses = match answer {
            Some(_) => 0,
            None => self.misses + 1,
        };
        let answer = answer.filter(|_| !outdated);
        if let Some(breakdown) = &answer {
            self.held = Some(breakdown.context());
        }
        if std::mem::take(&mut self.again) || outdated {
            self.ask();
        }
        answer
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

    pub(super) fn rewound(&mut self, before: Option<ContextBreakdown>, live: bool) {
        self.outdate();
        self.before_rewind = before;
        match live {
            true => self.ask(),
            false => self.release(),
        }
    }

    pub(super) fn restore(&mut self) -> Option<ContextBreakdown> {
        let before = self.before_rewind.take();
        self.held = before.as_ref().map(ContextBreakdown::context);
        before
    }
}
