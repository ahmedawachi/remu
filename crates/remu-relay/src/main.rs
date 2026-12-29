//! `remu-relay` — the signalling server binary.

#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use remu_relay::{
    primary_lan_ipv4, shutdown_signal, IceConfig, IceConfigError, Relay, RelayConfig,
    DEFAULT_TURN_TTL_SECS,
};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "remu-relay",
    version,
    about = "Signalling relay for Remu remote desktop"
)]
struct Cli {
    /// Address to bind. Defaults to every interface so peers on the same LAN
    /// can reach it.
    #[arg(long, env = "REMU_RELAY_HOST", default_value_t = IpAddr::V4(Ipv4Addr::UNSPECIFIED))]
    host: IpAddr,

    #[arg(long, env = "REMU_RELAY_PORT", default_value_t = 8765)]
    port: u16,

    /// Shared secret every client must present in `register`. Unset means the
    /// relay is open.
    #[arg(long, env = "REMU_RELAY_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// Address of a reverse proxy whose X-Forwarded-For header is believed.
    /// Repeat the flag, or comma-separate the variable, for more than one.
    /// Unset means the header is ignored whoever sends it.
    #[arg(
        long = "trusted-proxy",
        env = "REMU_RELAY_TRUSTED_PROXIES",
        value_delimiter = ',',
        value_name = "IP"
    )]
    trusted_proxies: Vec<IpAddr>,

    /// STUN server offered to desks, as given; repeat, or comma-separate the
    /// variable, for more than one.
    #[arg(
        long = "stun-url",
        env = "REMU_RELAY_STUN_URLS",
        value_delimiter = ',',
        value_name = "URL"
    )]
    stun_urls: Vec<String>,

    /// TURN server offered to desks with a short-lived credential; must be
    /// `turn:` over UDP. Needs --turn-secret-file.
    #[arg(
        long = "turn-url",
        env = "REMU_RELAY_TURN_URLS",
        value_delimiter = ',',
        value_name = "URL"
    )]
    turn_urls: Vec<String>,

    /// File whose first line is the secret shared with the TURN server
    /// (coturn's `static-auth-secret`). Read once at start-up.
    #[arg(long, env = "REMU_RELAY_TURN_SECRET_FILE", value_name = "PATH")]
    turn_secret_file: Option<PathBuf>,

    /// Seconds a minted TURN credential stays good for new allocations.
    #[arg(long, env = "REMU_RELAY_TURN_TTL_SECS", default_value_t = DEFAULT_TURN_TTL_SECS)]
    turn_ttl_secs: u32,

    /// Sustained registrations allowed per source address, per minute. 0
    /// disables the limit.
    #[arg(long, env = "REMU_RELAY_REGISTER_RATE", default_value_t = 30.0)]
    register_rate: f64,

    /// Registrations a source address may make back to back.
    #[arg(long, env = "REMU_RELAY_REGISTER_BURST", default_value_t = 10)]
    register_burst: u32,

    /// Sustained messages allowed per source address, per second. 0 disables
    /// the limit.
    #[arg(long, env = "REMU_RELAY_MESSAGE_RATE", default_value_t = 50.0)]
    message_rate: f64,

    /// Messages a source address may send back to back.
    #[arg(long, env = "REMU_RELAY_MESSAGE_BURST", default_value_t = 200)]
    message_burst: u32,

    /// Sustained `connect` attempts allowed per client, per minute. 0
    /// disables the limit.
    #[arg(long, env = "REMU_RELAY_CONNECT_RATE", default_value_t = 10.0)]
    connect_rate: f64,

    /// `connect` attempts a client may make back to back.
    #[arg(long, env = "REMU_RELAY_CONNECT_BURST", default_value_t = 20)]
    connect_burst: u32,

    /// Open connections the relay holds in total; past it, upgrades get 503.
    /// 0 means no cap.
    #[arg(long, env = "REMU_RELAY_MAX_CONNECTIONS", default_value_t = 20_000)]
    max_connections: usize,

    /// Open connections one client (IPv4 address or IPv6 /64) may hold; past
    /// it, upgrades get 429. 0 means no cap.
    #[arg(long, env = "REMU_RELAY_MAX_CONNECTIONS_PER_IP", default_value_t = 64)]
    max_connections_per_ip: usize,

    /// Open connections one IPv6 /48 may hold across all its /64s; past it,
    /// upgrades get 429. 0 means no cap.
    #[arg(
        long,
        env = "REMU_RELAY_MAX_CONNECTIONS_PER_IPV6_48",
        default_value_t = 256
    )]
    max_connections_per_ipv6_48: usize,

    /// Seconds a new connection may go without registering before it is
    /// closed. 0 means no limit.
    #[arg(long, env = "REMU_RELAY_REGISTER_TIMEOUT_SECS", default_value_t = 10)]
    register_timeout_secs: u64,

    /// Seconds a refused `register` is held open before it is closed, which
    /// is how often a refused desk comes back. 0 closes at once.
    #[arg(long, env = "REMU_RELAY_REFUSAL_LINGER_SECS", default_value_t = 30)]
    refusal_linger_secs: u64,

    /// Seconds between keepalive pings on an idle connection.
    #[arg(long, env = "REMU_RELAY_HEARTBEAT_SECS", default_value_t = 20)]
    heartbeat_secs: u64,

    /// Seconds a connection may stay silent — pongs included — before it is
    /// dropped.
    #[arg(long, env = "REMU_RELAY_PONG_TIMEOUT_SECS", default_value_t = 60)]
    pong_timeout_secs: u64,

    /// Messages that may queue for one client before it is dropped as too slow.
    #[arg(long, env = "REMU_RELAY_SEND_QUEUE", default_value_t = 64)]
    send_queue: usize,

    /// Log filter, e.g. `info`, `debug`, or `remu_relay=debug,axum=warn`.
    /// `RUST_LOG` overrides it.
    #[arg(long, env = "REMU_RELAY_LOG_LEVEL", default_value = "info")]
    log_level: String,
}

impl Cli {
    fn into_config(self) -> Result<RelayConfig, IceConfigError> {
        let ice = IceConfig::build(
            self.stun_urls,
            self.turn_urls,
            self.turn_secret_file.as_deref(),
            self.turn_ttl_secs,
        )?;
        Ok(RelayConfig {
            host: self.host,
            port: self.port,
            token: self.token,
            trusted_proxies: self.trusted_proxies,
            registrations_per_minute: self.register_rate,
            registration_burst: self.register_burst,
            messages_per_second: self.message_rate,
            message_burst: self.message_burst,
            connects_per_minute: self.connect_rate,
            connect_burst: self.connect_burst,
            max_connections: self.max_connections,
            max_connections_per_ip: self.max_connections_per_ip,
            max_connections_per_ipv6_48: self.max_connections_per_ipv6_48,
            register_timeout: Duration::from_secs(self.register_timeout_secs),
            refusal_linger: Duration::from_secs(self.refusal_linger_secs),
            heartbeat: Duration::from_secs(self.heartbeat_secs),
            pong_timeout: Duration::from_secs(self.pong_timeout_secs),
            send_queue_depth: self.send_queue,
            ice,
        })
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(&cli.log_level))
        .with_context(|| format!("invalid log filter {:?}", cli.log_level))?;
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let guarded = cli.token.is_some();
    let behind_proxy = !cli.trusted_proxies.is_empty();
    let config = match cli.into_config() {
        Ok(config) => config,
        Err(err) => {
            // Exit 2, as clap does for a bad flag: the configuration needs
            // fixing, and restarting will not help.
            eprintln!("remu-relay: {err}");
            std::process::exit(2);
        }
    };
    let stun = config.ice.stun_urls.len();
    let turn = config.ice.has_turn();
    let relay = Relay::bind(config).await?;
    let addr = relay.local_addr();

    info!(
        %addr,
        token_required = guarded,
        trusted_proxies = behind_proxy,
        stun_servers = stun,
        turn,
        "remu-relay listening"
    );
    info!("  local:   ws://localhost:{}", addr.port());
    info!("  health:  http://localhost:{}/healthz", addr.port());
    // Bound to one address (loopback behind a proxy, say), the LAN address is
    // not where peers can reach this relay, so it is not offered.
    if let Some(lan) = primary_lan_ipv4().filter(|_| addr.ip().is_unspecified()) {
        // The one line users actually need: what to type on the other machine.
        info!(
            "  LAN:     ws://{}:{}   <- share this with peers on this network",
            lan,
            addr.port()
        );
    }

    relay.serve_with_shutdown(shutdown_signal()).await?;
    info!("relay stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// Clap reads the environment, and the process has one environment, so
    /// every test here holds this while it parses.
    static ENV: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    const RELAY_ENV: [&str; 8] = [
        "REMU_RELAY_HOST",
        "REMU_RELAY_PORT",
        "REMU_RELAY_TRUSTED_PROXIES",
        "REMU_RELAY_LOG_LEVEL",
        "REMU_RELAY_STUN_URLS",
        "REMU_RELAY_TURN_URLS",
        "REMU_RELAY_TURN_SECRET_FILE",
        "REMU_RELAY_TURN_TTL_SECS",
    ];

    #[test]
    fn the_environment_file_the_public_server_renders_configures_the_relay() {
        let _env = ENV.lock();
        let dir = std::env::temp_dir().join(format!("remu-relay-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let secret = dir.join("turn.secret");
        std::fs::File::create(&secret)
            .unwrap()
            .write_all(b"pS3kQ0r7m2Vb1xYc9dLzT4wN8hJf6aGe5uKiOlRqWsE")
            .unwrap();

        // Exactly what /etc/remu/relay.env holds on remu.guardyn.dev.
        let rendered = [
            ("REMU_RELAY_HOST", "127.0.0.1"),
            ("REMU_RELAY_PORT", "8797"),
            ("REMU_RELAY_TRUSTED_PROXIES", "127.0.0.1"),
            ("REMU_RELAY_LOG_LEVEL", "info"),
            ("REMU_RELAY_STUN_URLS", "stun:remu.guardyn.dev:3478"),
            ("REMU_RELAY_TURN_URLS", "turn:remu.guardyn.dev:3478"),
        ];
        for (name, value) in rendered {
            std::env::set_var(name, value);
        }
        std::env::set_var("REMU_RELAY_TURN_SECRET_FILE", &secret);

        let parsed = Cli::try_parse_from(["remu-relay"]);
        for name in RELAY_ENV {
            std::env::remove_var(name);
        }
        let config = parsed.unwrap().into_config().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(config.host, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(config.port, 8797);
        assert_eq!(
            config.trusted_proxies,
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
        );
        assert_eq!(config.ice.stun_urls, vec!["stun:remu.guardyn.dev:3478"]);
        let turn = config.ice.turn.expect("TURN is configured");
        assert_eq!(turn.urls, vec!["turn:remu.guardyn.dev:3478"]);
        assert_eq!(turn.ttl_seconds, DEFAULT_TURN_TTL_SECS);
    }

    #[test]
    fn a_turn_url_without_a_secret_file_is_refused_at_start_up() {
        let _env = ENV.lock();
        let cli =
            Cli::try_parse_from(["remu-relay", "--turn-url", "turn:relay.example:3478"]).unwrap();
        assert!(matches!(
            cli.into_config(),
            Err(IceConfigError::TurnWithoutSecret)
        ));
    }

    #[test]
    fn trusted_proxies_are_taken_from_repeated_flags() {
        let _env = ENV.lock();
        let cli = Cli::try_parse_from([
            "remu-relay",
            "--trusted-proxy",
            "127.0.0.1",
            "--trusted-proxy",
            "::1",
        ])
        .unwrap();
        assert_eq!(
            cli.trusted_proxies,
            vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            ]
        );
    }

    #[test]
    fn a_trusted_proxy_that_is_not_an_ip_address_is_a_usage_error() {
        let _env = ENV.lock();
        let err = Cli::try_parse_from(["remu-relay", "--trusted-proxy", "proxy.local"])
            .expect_err("a host name must be refused");
        // Usage errors exit 2, which is what a supervisor reads as "fix the config".
        assert_eq!(err.exit_code(), 2);
    }
}
