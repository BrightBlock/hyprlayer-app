//! What a tab view reads and calls the server through, handed to its kind at registration:
//! a view never reaches into `Navigation`.

use std::future::Future;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;

use crate::connection::Connection;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::settings::store::Settings;
use crate::io::Io;
use crate::query::{Fetch, Query};

#[derive(Clone)]
pub struct Services {
    pub connection: Entity<Connection>,
    pub io: Io,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub settings: Entity<Settings>,
}

impl Services {
    pub fn query<V: 'static, K: Clone + Send + 'static, T: Send + 'static>(
        &self,
        key: K,
        topics: &'static [Topic],
        fetch: Fetch<K, T>,
        cx: &mut Context<V>,
    ) -> Entity<Query<K, T>> {
        let (connection, io) = (self.connection.clone(), self.io.clone());
        cx.new(|cx| Query::new(key, topics, fetch, connection, io, cx))
    }

    pub fn scoped_query<V: 'static, K: Clone + Send + 'static, T: Send + 'static>(
        &self,
        key: K,
        topics: &'static [Topic],
        scope: impl Fn(&hyprlayer_core::models::RuntimeEvent) -> bool + 'static,
        fetch: Fetch<K, T>,
        cx: &mut Context<V>,
    ) -> Entity<Query<K, T>> {
        let (connection, io) = (self.connection.clone(), self.io.clone());
        cx.new(|cx| Query::new(key, topics, fetch, connection, io, cx).with_scope(scope))
    }

    /// Runs `call` on the io thread with the live client, then `done` on the view, never inline.
    pub fn call<V: 'static, T: Send + 'static, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut V, Result<T, UiError>, &mut Context<V>) + 'static,
        cx: &mut Context<V>,
    ) where
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let landed = self.land(call, cx);
        cx.spawn(async move |this, cx| {
            let result = landed.await;
            let _ = this.update(cx, |this, cx| done(this, result, cx));
        })
        .detach();
    }

    /// `call` for a `done` that must run even after the view that asked is gone.
    pub fn call_app<T: Send + 'static, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(Result<T, UiError>, &mut App) + 'static,
        cx: &App,
    ) where
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let landed = self.land(call, cx);
        cx.spawn(async move |cx| {
            let result = landed.await;
            cx.update(|cx| done(result, cx));
        })
        .detach();
    }

    /// `call` for a `done` that needs the window, to close a dialog or move focus.
    pub fn call_in<V: 'static, T: Send + 'static, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut V, Result<T, UiError>, &mut Window, &mut Context<V>) + 'static,
        window: &Window,
        cx: &mut Context<V>,
    ) where
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let landed = self.land(call, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = landed.await;
            let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
        })
        .detach();
    }

    fn land<T: Send + 'static, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        cx: &App,
    ) -> impl Future<Output = Result<T, UiError>> + 'static
    where
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let client = self.connection.read(cx).client();
        let landed = self.io.spawn(async move {
            match client {
                Some(client) => call(client).await.map_err(UiError::from),
                None => Err(UiError::disconnected()),
            }
        });
        async move { landed.await.unwrap_or_else(|_| Err(UiError::cancelled())) }
    }
}
