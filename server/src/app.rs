//! Assembles server dependencies and starts the application services.
use std::{future::IntoFuture, net::SocketAddr, time::Duration};

use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::{
    api,
    config::{Config, ConsoleSource},
    control,
    control::ControlService,
    cursor::{
        prompting::{PromptAssets, PromptCompiler},
        transport::TransportRegistry,
    },
    diagnostics::{DiagnosticsConfig, DiagnosticsHub},
    local_app::CursorHarness,
    plugin::{PluginRegistry, PluginRuntime},
    provider::ProviderRouter,
    search::WebCache,
    store::Store,
    Result,
};

pub struct App {
    config: Config,
    router: axum::Router,
    registry: TransportRegistry,
    harness: CursorHarness,
    store: Store,
    control: ControlService,
}

impl App {
    pub async fn new(mut config: Config) -> Result<Self> {
        let store = Store::connect(&config.database_url).await?;
        let diagnostics_config = DiagnosticsConfig {
            enabled: true,
            github_repository: std::env::var("CURSOR_DIAGNOSTICS_GITHUB_REPOSITORY")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "linanwanttodo/grok-build-byok".to_string()),
            retention_days: 7,
            max_events: 200,
            log_window: Duration::from_secs(120),
            data_dir: crate::config::managed_data_dir()?.join("diagnostics"),
            app_version: config.app_version.clone(),
        };
        // The unit-test binary calls `App::new` with the real data directory;
        // installing the global hook there would record unrelated test panics
        // as fatal app crashes in the user's diagnostics store.
        #[cfg(not(test))]
        let diagnostics_data_dir = diagnostics_config.data_dir.clone();
        let diagnostics = init_diagnostics(store.clone(), diagnostics_config).await;
        #[cfg(not(test))]
        crate::diagnostics::install_panic_hook(diagnostics_data_dir.clone());
        #[cfg(not(test))]
        if let Some(hub) = &diagnostics {
            if let Err(error) = crate::diagnostics::recover_crash_files(hub, &diagnostics_data_dir)
            {
                tracing::warn!(%error, "failed to recover diagnostic crash files");
            }
        }
        if config.use_persisted_ports {
            config
                .listen_addr
                .set_port(store.port_settings().await?.service_port);
        }
        let assets = PromptAssets::embedded()?;
        let compiler = PromptCompiler::with_compaction_prompt_path(
            assets,
            crate::config::compaction_prompt_path()?,
        );
        let plugin_runtime = PluginRuntime::managed()?;
        let plugins = PluginRegistry::managed(
            store.clone(),
            plugin_runtime.clone(),
            config.app_version.clone(),
        )?;
        let clients = crate::network::NetworkClients::new(store.clone());
        let provider = std::sync::Arc::new(ProviderRouter::new(
            store.clone(),
            plugins.clone(),
            clients.clone(),
            config.provider_request_timeout,
            config.provider_stream_idle_timeout,
        ));
        let byok = api::byok::router(
            store.clone(),
            plugins.clone(),
            provider.clone(),
            Some(api::byok::NativeForwarder::new(
                store.clone(),
                clients.clone(),
                config.provider_request_timeout,
                config.provider_stream_idle_timeout,
            )),
        );
        let registry = TransportRegistry::with_plugins(
            store.clone(),
            provider.clone(),
            compiler,
            WebCache::managed()?,
            plugins.clone(),
            crate::config::managed_data_dir()?.join("rules"),
        );
        let control = control::ControlService::new(
            store.clone(),
            provider,
            plugin_runtime,
            plugins,
            clients.clone(),
            config.manage_cursor,
        )?;
        if let Some(hub) = diagnostics {
            #[cfg(not(test))]
            DiagnosticsHub::install_global(hub.clone());
            control.set_diagnostics(hub);
        }
        let harness = control.cursor_harness().clone();
        let routes = api::cursor::routers(registry.clone(), clients.clone(), store.clone())?;
        harness.set_agent_router(routes.agent);
        let mut router = routes.main.merge(byok);
        router = match &config.console {
            Some(ConsoleSource::Directory(directory)) => {
                router.merge(control::web_router(control.clone(), directory))
            }
            Some(ConsoleSource::Proxy(target)) => {
                router.merge(control::proxy_web_router(control.clone(), target.clone()))
            }
            None => router.merge(control::api_router(control.clone())),
        };
        Ok(Self {
            router,
            registry,
            harness,
            store,
            control,
            config,
        })
    }

    pub fn merge_router(mut self, router: axum::Router) -> Self {
        self.router = self.router.merge(router);
        self
    }

    pub async fn bind(&self) -> Result<TcpListener> {
        let requested = self.config.listen_addr;
        let listener = bind_service_listener(requested, self.config.use_persisted_ports).await?;
        if self.config.use_persisted_ports {
            self.store
                .set_service_port(listener.local_addr()?.port())
                .await?;
        }
        Ok(listener)
    }

    pub fn harness(&self) -> CursorHarness {
        self.harness.clone()
    }

    pub fn store(&self) -> Store {
        self.store.clone()
    }

    pub fn control(&self) -> ControlService {
        self.control.clone()
    }

    pub fn router(&self) -> axum::Router {
        self.router.clone()
    }

    pub async fn serve(self) -> Result<()> {
        let listener = self.bind().await?;
        let shutdown = CancellationToken::new();
        let signal_shutdown = shutdown.clone();
        let running = self.serve_on(listener, shutdown);
        tokio::pin!(running);
        tokio::select! {
            result = &mut running => result,
            () = shutdown_signal() => {
                tracing::info!("shutdown signal received; cancelling active runs");
                signal_shutdown.cancel();
                running.await
            }
        }
    }

    pub async fn serve_on(self, listener: TcpListener, shutdown: CancellationToken) -> Result<()> {
        let address = listener.local_addr()?;
        self.harness.set_backend_addr(address);
        tracing::info!(%address, "cursor server listening");
        if self.config.manage_cursor {
            let auto_harness = self.harness.clone();
            tokio::spawn(async move {
                if let Err(error) = auto_harness.auto_restore().await {
                    tracing::warn!(%error, "automatic cursor takeover restore failed");
                }
            });
        }
        let manage_cursor = self.config.manage_cursor;
        let registry = self.registry;
        let harness = self.harness;
        let graceful = shutdown.clone();
        let server = axum::serve(listener, self.router)
            .with_graceful_shutdown(async move {
                graceful.cancelled().await;
            })
            .into_future();
        tokio::pin!(server);

        tokio::select! {
            result = &mut server => {
                let outcome = result;
                stop_cursor_takeover(manage_cursor, &harness).await;
                outcome?
            },
            () = shutdown.cancelled() => {
                stop_cursor_takeover(manage_cursor, &harness).await;
                registry.shutdown().await;
                match tokio::time::timeout(Duration::from_secs(10), &mut server).await {
                    Ok(result) => result?,
                    Err(_) => tracing::warn!("graceful shutdown timed out; forcing server close"),
                }
            }
        }
        Ok(())
    }
}

/// Latches the shutdown state before stopping the takeover, so the proxy
/// supervisor and the UI status poll cannot restart it while the server
/// drains and leave Cursor pointing at a dead proxy port.
async fn stop_cursor_takeover(manage_cursor: bool, harness: &CursorHarness) {
    if !manage_cursor {
        return;
    }
    harness.begin_shutdown();
    if let Err(error) = harness.disable().await {
        tracing::warn!(%error, "failed to disable Cursor harness during shutdown");
    }
}

/// Diagnostics is optional: storage failures must never prevent the main
/// service from starting.
async fn init_diagnostics(
    store: Store,
    config: DiagnosticsConfig,
) -> Option<std::sync::Arc<DiagnosticsHub>> {
    match DiagnosticsHub::new(config, store).await {
        Ok(hub) => Some(hub),
        Err(error) => {
            tracing::warn!(%error, "failed to initialize diagnostics; continuing without it");
            None
        }
    }
}

async fn bind_service_listener(
    requested: SocketAddr,
    allow_random_fallback: bool,
) -> Result<TcpListener> {
    match TcpListener::bind(requested).await {
        Ok(listener) => Ok(listener),
        Err(error) if allow_random_fallback && requested.port() != 0 => {
            tracing::warn!(%requested, %error, "configured service port unavailable; selecting a random port");
            Ok(TcpListener::bind(SocketAddr::new(requested.ip(), 0)).await?)
        }
        Err(error) => Err(error.into()),
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn standalone_service_still_serves_health() {
        let mut config = Config::from_env().unwrap();
        config.database_url = "sqlite::memory:".into();
        config.manage_cursor = false;
        let app = App::new(config).await.unwrap();
        let response = app
            .router()
            .oneshot(
                Request::get("/__byok-api__/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn standalone_startup_skips_takeover() {
        let mut config = Config::from_env().unwrap();
        config.database_url = "sqlite::memory:".into();
        config.manage_cursor = false;
        let app = App::new(config).await.unwrap();
        let harness = app.harness();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shutdown = CancellationToken::new();
        let running = tokio::spawn(app.serve_on(listener, shutdown.clone()));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(harness.proxy_port().await, None);
        shutdown.cancel();
        running.await.unwrap().unwrap();
        assert_eq!(harness.proxy_port().await, None);
    }

    #[test]
    fn desktop_startup_retains_takeover() {
        assert!(Config::desktop().unwrap().manage_cursor);
    }
}
