use std::collections::HashMap;

use gpui::{App, Entity};
use hyprlayer_client::hosts::Target;

use crate::connection::Connection;
use crate::query::Query;

pub(super) struct Kept<T> {
    host: Option<Target>,
    lists: HashMap<String, T>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self {
            host: None,
            lists: HashMap::new(),
        }
    }
}

impl<T: Clone + Send + 'static> Kept<T> {
    fn on_host(&mut self, connection: &Entity<Connection>, cx: &App) {
        let host = connection.read(cx).target();
        if self.host.as_ref() != Some(host) {
            self.host = Some(host.clone());
            self.lists.clear();
        }
    }

    pub(super) fn keep(
        &mut self,
        project: &str,
        list: &Entity<Query<String, T>>,
        connection: &Entity<Connection>,
        cx: &App,
    ) {
        self.on_host(connection, cx);
        if let Some(list) = list.read(cx).current(cx) {
            self.lists.insert(project.to_string(), list.clone());
        }
    }

    pub(super) fn of(
        &mut self,
        project: &str,
        connection: &Entity<Connection>,
        cx: &App,
    ) -> Option<T> {
        self.on_host(connection, cx);
        self.lists.get(project).cloned()
    }
}
