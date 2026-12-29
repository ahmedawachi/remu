//! Binding, routing and the lifetime of the server itself.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use remu_proto::{PeerId, MAX_SIGNALING_MESSAGE_BYTES};
use tokio::net::TcpListener;
use tracing::{debug, info, warn};

use crate::bindings::{self, Bindings};
use crate::client_addr;
use crate::config::RelayConfig;
use crate::connection;
use crate::error::RelayError;
use crate::limits::{Caps, Connections, Refused};
use crate::rate::{Quota, RateLimiter};
use crate::registry::Registry;
use crate::store::Store;
use crate::turn::unix_now;

/// How often connected desks are marked as using their IDs and expired IDs are
/// let go.
const MAINTENANCE: Duration = Duration::from_secs(600);

#[derive(Debug)]
pub struct AppState {
    pub config: RelayConfig,
    pub registry: Registry,
    pub limiter: RateLimiter,
    /// Budget for new bindings, counted per [`LimitKey::site`].
    ///
    /// [`LimitKey::site`]: crate::client_addr::LimitKey::site
    pub new_ids: RateLimiter,
    /// The same, counted per [`LimitKey::region`].
    ///
    /// [`LimitKey::region`]: crate::client_addr::LimitKey::region
    pub new_ids_wide: RateLimiter,
    pub bindings: Bindings,
    pub connections: Arc<Connections>,
}

pub type Shared = Arc<AppState>;

/// A bound, not-yet-serving relay.
///
/// Binding is separate from serving so a caller — the binary, or a test on
/// port 0 — can learn the real listening address before traffic starts.
#[derive(Debug)]
pub struct Relay {
    listener: TcpListener,
    local_addr: SocketAddr,
    state: Shared,
}

/// A cheap, cloneable view of a running relay's state, for health endpoints
/// and tests.
#[derive(Debug, Clone)]
pub struct RelayHandle {
    state: Shared,
}

impl RelayHandle {
    pub fn connected_clients(&self) -> usize {
        self.state.registry.client_count()
    }

    pub fn is_online(&self, peer: PeerId) -> bool {
        self.state.registry.is_online(peer)
    }

    pub fn uptime(&self) -> Duration {
        self.state.registry.started_at().elapsed()
    }
}

impl Relay {
    pub async fn bind(config: RelayConfig) -> Result<Self, RelayError> {
        let addr = SocketAddr::new(config.host, config.port);
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|source| RelayError::Bind { addr, source })?;
        let local_addr = listener.local_addr().map_err(RelayError::LocalAddr)?;
        // After the port: a second relay started on the same directory by
        // mistake fails above, before it touches the file.
        let bindings = open_bindings(&config)?;
        let new_ids = |share: u32| {
            let per_second = config.new_ids_per_hour / 3600.0 * f64::from(share);
            let burst = config.new_id_burst.saturating_mul(share);
            RateLimiter::new(RateLimiter::quota(per_second, burst), Quota::unlimited())
        };
        let (new_ids, new_ids_wide) = (new_ids(1), new_ids(bindings::WIDE_SHARE));
        let limiter = RateLimiter::from_config(&config);
        let connections = Connections::new(Caps {
            total: config.max_connections,
            per_key: config.max_connections_per_ip,
            per_site: config.max_connections_per_ipv6_48,
        });
        Ok(Self {
            listener,
            local_addr,
            state: Arc::new(AppState {
                config,
                registry: Registry::new(),
                limiter,
                new_ids,
                new_ids_wide,
                bindings,
                connections,
            }),
        })
    }

    /// The address actually bound, which is what resolves port 0.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn handle(&self) -> RelayHandle {
        RelayHandle {
            state: Arc::clone(&self.state),
        }
    }

    /// Serves until `shutdown` resolves.
    pub async fn serve_with_shutdown<F>(self, shutdown: F) -> Result<(), RelayError>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let app = router(Arc::clone(&self.state));
        let serve = axum::serve(
            self.listener,
            // Connection info, not `X-Forwarded-For`: the rate limiter must
            // key on an address the client cannot choose for itself. The
            // header is honoured only from a peer the operator named as a
            // proxy; see `client_addr`.
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown);
        tokio::select! {
            served = serve => served.map_err(RelayError::Serve),
            () = maintain(&self.state) => Ok(()),
        }
    }
}

fn open_bindings(config: &RelayConfig) -> Result<Bindings, RelayError> {
    let store = match &config.data_dir {
        Some(dir) => Store::open(dir, bindings::NAMESPACES, config.store_skip_corrupt)?,
        None => Store::in_memory(bindings::NAMESPACES),
    };
    let limits = bindings::Limits {
        max_ids: config.max_ids,
        per_network: config.max_ids_per_network,
        ttl: config.id_ttl.as_secs(),
    };
    let bindings = Bindings::load(store, limits, unix_now())?;
    match &config.data_dir {
        Some(dir) => info!(path = %dir.display(), ids = bindings.counts().owned, "desk IDs loaded"),
        None => warn!(
            "no data directory (--data-dir): this relay forgets which desk owns which ID when \
             it restarts, and until its owner is back anyone can ask for it"
        ),
    }
    if config.data_dir.is_some() && config.public_hosts.is_empty() {
        warn!(
            "no public name (--public-host): another relay could pass this one's challenge on \
             to a desk and register as it"
        );
    }
    Ok(bindings)
}

/// Never returns.
async fn maintain(state: &AppState) {
    let mut every = tokio::time::interval(MAINTENANCE);
    loop {
        every.tick().await;
        state
            .bindings
            .maintain(unix_now(), &state.registry.online());
    }
}

fn router(state: Shared) -> Router {
    Router::new()
        // `any` rather than `get`: the upgrade arrives as GET over HTTP/1.1 and
        // as CONNECT over HTTP/2, and axum's extractor handles both.
        .route("/", any(ws_handler))
        .route("/healthz", get(healthz))
        .route("/stats", get(stats))
        .with_state(state)
}

/// Whether the process is up, and nothing else: it is reachable by anyone
/// through the proxy, and how many desks a relay holds is not theirs to know.
async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

/// Counters for the operator, answered only to a request made on this machine
/// straight to the relay. The proxy also connects from loopback but always
/// adds `X-Forwarded-For`, so anything that came through it gets 404, as does
/// everyone else.
async fn stats(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Shared>,
) -> Response {
    let forwarded = headers.contains_key("x-forwarded-for").then_some("");
    if !client_addr::is_direct_loopback(peer.ip(), forwarded) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let ids = state.bindings.counts();
    Json(serde_json::json!({
        "status": "ok",
        "uptimeSeconds": state.registry.started_at().elapsed().as_secs(),
        "connections": state.connections.total(),
        "registered": state.registry.client_count(),
        "sessions": state.registry.session_count(),
        "ids": {
            "kept": ids.owned,
            "max": state.config.max_ids,
            "nearlyFull": state.bindings.is_nearly_full(),
            "heldBack": ids.kept_back,
            "lent": ids.lent,
            "persistent": state.bindings.is_persistent(),
            "healthy": state.bindings.is_healthy(),
        },
        "limiterKeys": state.limiter.tracked_addresses(),
        "turn": { "configured": state.config.ice.has_turn() },
    }))
    .into_response()
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Shared>,
) -> Response {
    let client = match client_addr::resolve(
        peer.ip(),
        forwarded_for(&headers),
        &state.config.trusted_proxies,
    ) {
        Ok(client) => client,
        Err(err) => {
            warn!(proxy = %peer.ip(), "refused an upgrade: {err}");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };
    // Counted before the upgrade, so a refusal costs one short HTTP answer;
    // the slot is held by the connection's task and freed when it ends.
    let slot = match state.connections.try_acquire(client.key) {
        Ok(slot) => slot,
        Err(Refused::PerAddress) => {
            debug!(ip = %client.ip, "refused an upgrade: too many connections from this client");
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        Err(Refused::PerSite) => {
            debug!(ip = %client.ip, "refused an upgrade: too many connections from this /48");
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        Err(Refused::Total) => {
            warn!("refused an upgrade: the relay is at its connection cap");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    // The cap is enforced here, in tungstenite, so an oversized message is
    // refused while it is still arriving rather than after it is buffered.
    ws.max_message_size(MAX_SIGNALING_MESSAGE_BYTES)
        .max_frame_size(MAX_SIGNALING_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            connection::run(socket, client, state).await;
            drop(slot);
        })
}

/// The last `X-Forwarded-For` header: the one the nearest proxy wrote, if it
/// appended rather than replaced. A value that is not text reads as empty,
/// which then fails to parse as an address, as it should.
fn forwarded_for(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .map(|value| value.to_str().unwrap_or_default())
}

/// Resolves on SIGINT, or on SIGTERM where the platform has it.
pub async fn shutdown_signal() {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            // Without a signal handler the only sane behaviour is to keep
            // serving and let the supervisor kill the process.
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                sigterm.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = interrupt => info!("interrupted; shutting down"),
        _ = terminate => info!("terminated; shutting down"),
    }
}
