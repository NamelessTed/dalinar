//! Booting the service: bind, build the router, start background tasks.
//! The accept loop itself (and network access switching) is `server.rs`.

use std::io;
use std::net::SocketAddr;

use axum::Router;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::adapters::Adapters;
use crate::api;
use crate::config::ServiceConfig;
use crate::gateway;
use crate::state::AppState;

/// A running service. Dropping it stops the server and its background tasks.
pub struct Service {
    local_addr: SocketAddr,
    state: AppState,
    tasks: Vec<JoinHandle<()>>,
}

impl Service {
    /// Bind `config.listen` and start serving in the current Tokio runtime.
    pub async fn start(config: ServiceConfig, adapters: Adapters) -> io::Result<Self> {
        let listener = TcpListener::bind(config.listen).await?;
        let local_addr = listener.local_addr()?;
        let state = AppState::new(config, local_addr, adapters);

        let app = router(state.clone());
        state.listener.start(listener, app).await;

        let tasks = background_tasks(&state);
        Ok(Self {
            local_addr,
            state,
            tasks,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Shut down cleanly (what SIGTERM does to the `dalinar` binary): stop
    /// serving (loopback and network listener, every open connection) and
    /// starting things, then stop every Instance and wait until their
    /// containers are gone. Dropping instead leaves containers running.
    pub async fn shut_down(mut self) {
        self.state.listener.close();
        for t in &self.tasks {
            t.abort();
        }
        self.tasks.clear();
        self.state.instances.shut_down().await;
    }

    /// Stop like a crash would (Instances and containers are left alone),
    /// but wait until the listener, every connection and every background
    /// task has really ended, instead of hoping the runtime got to them
    /// (STD-4). For tests that restart on the same data dir.
    pub async fn stop(mut self) {
        self.state.listener.close_and_wait().await;
        for t in std::mem::take(&mut self.tasks) {
            t.abort();
            let _ = t.await;
        }
    }

    /// Serve until the process ends.
    pub async fn wait(self) {
        std::future::pending::<()>().await
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.state.listener.close();
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Long-running module tasks, one line per module.
fn background_tasks(state: &AppState) -> Vec<JoinHandle<()>> {
    vec![
        tokio::spawn(crate::devices::monitor::run(state.clone())),
        tokio::spawn(crate::converter::run(state.converter.clone())),
        tokio::spawn(crate::setup_steps::run(state.setup_steps.clone())),
        tokio::spawn(crate::downloads::run(state.downloads.clone())),
        tokio::spawn({
            let installer = state.installer.clone();
            async move { installer.reconcile().await }
        }),
        tokio::spawn({
            let instances = state.instances.clone();
            async move { instances.remove_leftovers().await }
        }),
        tokio::spawn({
            let instances = state.instances.clone();
            // Right after a self-update, also the Profiles that were running.
            let resume = state.self_update.take_resume();
            async move { instances.start_autostart(&resume).await }
        }),
        tokio::spawn(crate::profiles::repair::run(
            state.profiles.clone(),
            state.events.clone(),
        )),
        tokio::spawn(crate::monitoring::task::run(state.clone())),
        tokio::spawn(state.self_update.clone().run()),
        // The upstream-version check (engine-catalog-freshness 01): skipped
        // when no Engine declares an `[upstream_check]` block.
        tokio::spawn(crate::upstream_check::run(state.upstream_checker.clone())),
    ]
}

fn router(state: AppState) -> Router {
    Router::new()
        .merge(api::router())
        .merge(gateway::router())
        .fallback(crate::ui::serve)
        // Every request, local or remote, passes the access rules (19).
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::access::guard::check,
        ))
        .with_state(state)
}
