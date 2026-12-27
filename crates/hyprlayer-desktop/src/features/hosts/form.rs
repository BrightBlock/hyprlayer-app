use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Focusable as _, Subscription, Task, Window,
};
use hyprlayer_client::hosts::{Host, HostsChange};
use hyprlayer_ui::input::{InputEvent, InputState};

use super::Hosts;
use super::domain::{destination_problem, to_host};
use crate::error::UiError;

pub(super) type OnInput<V> = fn(&mut V, EntityId, &InputEvent, &mut Window, &mut Context<V>);

pub(super) struct Form {
    pub label: Entity<InputState>,
    pub destination: Entity<InputState>,
    pub saved: Option<Host>,
    sending: Option<Host>,
    failed: Option<String>,
    _subs: [Subscription; 2],
}

impl Form {
    pub fn new<V: 'static>(
        saved: Option<Host>,
        label_hint: &'static str,
        on_input: OnInput<V>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let (destination, label) = saved
            .as_ref()
            .map(|h| (h.destination.clone(), h.label.clone()))
            .unwrap_or_default();
        let mut input = |hint: &'static str, value: String| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value)
            })
        };
        let label = input(label_hint, label);
        let destination = input("you@devbox.local", destination);
        let id = label.entity_id();
        let subs = [&label, &destination].map(|input| {
            cx.subscribe_in(
                input,
                window,
                move |view, _, event: &InputEvent, window, cx| {
                    on_input(view, id, event, window, cx)
                },
            )
        });
        Self {
            label,
            destination,
            saved,
            sending: None,
            failed: None,
            _subs: subs,
        }
    }

    pub fn id(&self) -> EntityId {
        self.label.entity_id()
    }

    pub fn focus_label(&self, window: &mut Window, cx: &mut App) {
        self.label.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub fn focus_destination(&self, window: &mut Window, cx: &mut App) {
        self.destination.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub fn typed(&self, cx: &App) -> Host {
        to_host(
            &self.destination.read(cx).value(),
            &self.label.read(cx).value(),
        )
    }

    pub fn is_for(&self, destination: &str) -> bool {
        [&self.saved, &self.sending]
            .into_iter()
            .flatten()
            .any(|h| h.destination == destination)
    }

    pub fn problem(&self, hosts: &[Host], cx: &App) -> Option<String> {
        let typed = self.typed(cx).destination;
        if typed.is_empty() {
            return self
                .saved
                .is_some()
                .then(|| "SSH destination required.".into());
        }
        destination_problem(
            &typed,
            hosts.iter().filter(|h| !self.is_for(&h.destination)),
        )
    }

    pub fn error(&self, hosts: &[Host], cx: &App) -> Option<String> {
        self.problem(hosts, cx).or_else(|| self.failed.clone())
    }

    pub fn can_save(&self, hosts: &[Host], cx: &App) -> bool {
        !self.saving()
            && !self.typed(cx).destination.is_empty()
            && self.problem(hosts, cx).is_none()
    }

    pub fn saving(&self) -> bool {
        self.sending.is_some()
    }

    pub fn is_saved(&self, cx: &App) -> bool {
        self.saved.as_ref() == Some(&self.typed(cx))
    }

    pub fn save(&mut self, hosts: &Entity<Hosts>, cx: &mut App) -> Task<Result<(), UiError>> {
        let host = self.typed(cx);
        self.sending = Some(host.clone());
        self.failed = None;
        let change = match &self.saved {
            Some(saved) => HostsChange::Edit {
                destination: saved.destination.clone(),
                host,
            },
            None => HostsChange::Add(host),
        };
        hosts.update(cx, |h, cx| h.save(change, cx))
    }

    pub fn settle(&mut self, result: Result<(), UiError>) {
        if let Some(sent) = self.sending.take() {
            match result {
                Ok(()) => self.saved = Some(sent),
                Err(e) => self.failed = Some(e.message),
            }
        }
    }

    pub fn finish(mut self, hosts: &Entity<Hosts>, cx: &mut App) {
        self.saved = self.sending.take().or(self.saved);
        if self.is_saved(cx) {
            return;
        }
        let typed = self.typed(cx);
        match self.problem(&hosts.read(cx).file.hosts, cx) {
            Some(problem) => hosts.update(cx, |h, cx| h.dropped(problem, &typed, cx)),
            None => self.save(hosts, cx).detach(),
        }
    }
}
