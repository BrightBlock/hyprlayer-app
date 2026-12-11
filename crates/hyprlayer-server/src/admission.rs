//! The gate `shutdown_when_idle` closes. While it is closed no request starts, so the idle the
//! server reads is still the idle it stops on: reading and stopping are one step.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct Admission {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Default)]
struct State {
    closed: bool,
    in_flight: usize,
    /// An agent asked something while the gate was closed: it is doing something.
    knocked: bool,
}

/// An admitted request; it counts as in flight until dropped.
pub(crate) struct Ticket<'a>(&'a Admission);

/// The closed gate. Dropping it opens the gate again; `keep` leaves it closed for good.
pub(crate) struct Closed<'a>(&'a Admission);

impl Admission {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits while the gate is closed. `from_agent` marks the knock: an agent or its hook
    /// reporting means work is going on.
    pub(crate) async fn enter(&self, from_agent: bool) -> Ticket<'_> {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state();
                if !state.closed {
                    state.in_flight += 1;
                    return Ticket(self);
                }
                state.knocked |= from_agent;
            }
            notified.await;
        }
    }

    /// Closes the gate once every admitted request has finished. `None` when one is still
    /// running after `wait`, or the gate is already closed; the gate is then open again.
    pub(crate) async fn close(&self, wait: Duration) -> Option<Closed<'_>> {
        {
            let mut state = self.state();
            if state.closed {
                return None;
            }
            state.closed = true;
            state.knocked = false;
        }
        let closed = Closed(self);
        let drained = tokio::time::timeout(wait, async {
            loop {
                let notified = self.changed.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.state().in_flight == 0 {
                    return;
                }
                notified.await;
            }
        })
        .await
        .is_ok();
        drained.then_some(closed)
    }
}

impl Closed<'_> {
    pub(crate) fn knocked(&self) -> bool {
        self.0.state().knocked
    }

    /// The server is stopping: nothing is admitted again.
    pub(crate) fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for Closed<'_> {
    fn drop(&mut self) {
        self.0.state().closed = false;
        self.0.changed.notify_waiters();
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.0.state().in_flight -= 1;
        self.0.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const WAIT: Duration = Duration::from_millis(200);

    #[tokio::test]
    async fn a_request_in_flight_keeps_the_gate_from_closing() {
        let gate = Admission::default();
        let ticket = gate.enter(false).await;
        assert!(gate.close(WAIT).await.is_none());
        drop(ticket);
        assert!(gate.close(WAIT).await.is_some());
    }

    #[tokio::test]
    async fn a_closed_gate_holds_new_requests_until_it_opens() {
        let gate = Arc::new(Admission::default());
        let closed = gate.close(WAIT).await.expect("nothing in flight");
        let waiting = tokio::spawn({
            let gate = gate.clone();
            async move {
                let _ticket = gate.enter(false).await;
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "admitted through a closed gate");
        assert!(
            !closed.knocked(),
            "a desktop's request is not an agent at work"
        );
        drop(closed);
        waiting.await.unwrap();
    }

    #[tokio::test]
    async fn an_agent_knocking_on_the_closed_gate_is_seen() {
        let gate = Arc::new(Admission::default());
        let closed = gate.close(WAIT).await.expect("nothing in flight");
        let knock = tokio::spawn({
            let gate = gate.clone();
            async move {
                let _ticket = gate.enter(true).await;
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(closed.knocked());
        drop(closed);
        knock.await.unwrap();
    }
}
