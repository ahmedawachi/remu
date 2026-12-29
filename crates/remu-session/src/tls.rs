//! The TLS client configuration every `wss://` relay connection uses.
//!
//! One crypto provider, `ring`, always passed explicitly. tokio-tungstenite
//! given no connector would build its own configuration through
//! `ClientConfig::builder()`, which looks up a process-wide provider and panics
//! when crate features do not pick exactly one; [`crate::dial`] never takes that
//! path, and [`install_process_provider`] covers any dependency that does.
//!
//! Trust comes from two lists. The compiled-in Mozilla roots make a first run
//! work on any machine, including a minimal Linux box without a
//! `ca-certificates` package. The operating system's roots cover a
//! self-hoster's private authority and a corporate TLS-inspecting proxy, and
//! are where every other program on the machine looks too. The code that
//! decides whether a certificate is good (webpki over ring) is the same on
//! every platform; only loading the OS roots is platform code.

use std::sync::Arc;

use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};
use tokio::sync::OnceCell;

/// The operating system's roots, read once per process.
///
/// Reading them can take hundreds of milliseconds (the macOS keychain), so it
/// happens on a blocking thread and only on the first `wss://` dial.
static NATIVE_ROOTS: OnceCell<Vec<CertificateDer<'static>>> = OnceCell::const_new();

/// The configuration built from the default roots, shared by every dial that
/// adds none of its own.
static DEFAULT_CONFIG: OnceCell<Arc<ClientConfig>> = OnceCell::const_new();

/// Makes `ring` the process-wide default crypto provider.
///
/// Remu's own TLS never relies on the default; this is a guard so that a
/// dependency which does call `ClientConfig::builder()` gets ring instead of a
/// panic. Call once, early in `main`. Calling it again, or after something else
/// installed a provider, changes nothing.
pub fn install_process_provider() {
    // `Err` only means a provider is already installed, which is the outcome
    // this function exists to reach.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The client configuration for a `wss://` dial.
///
/// `extra_roots` is for tests, which trust a throwaway authority. It is not a
/// user setting: a private authority belongs in the operating system's store,
/// where this function finds it anyway.
pub async fn client_config(
    extra_roots: &[CertificateDer<'static>],
) -> Result<Arc<ClientConfig>, rustls::Error> {
    if extra_roots.is_empty() {
        return DEFAULT_CONFIG
            .get_or_try_init(|| async { build(native_roots().await, &[]) })
            .await
            .cloned();
    }
    build(native_roots().await, extra_roots)
}

async fn native_roots() -> &'static [CertificateDer<'static>] {
    NATIVE_ROOTS
        .get_or_init(|| async {
            match tokio::task::spawn_blocking(load_native_roots).await {
                Ok(certs) => certs,
                Err(err) => {
                    tracing::warn!(%err, "reading the system's trusted certificates failed");
                    Vec::new()
                }
            }
        })
        .await
}

fn load_native_roots() -> Vec<CertificateDer<'static>> {
    let result = rustls_native_certs::load_native_certs();
    // Never fatal: the compiled-in list still holds every public authority, and
    // one unreadable keychain entry must not cost the user the other hundred.
    for err in &result.errors {
        tracing::warn!(%err, "skipped part of the system's trusted certificates");
    }
    result.certs
}

/// The compiled-in roots, then the operating system's, then any extras.
///
/// Certificates that do not parse are skipped, for the same reason the load
/// errors above are not fatal.
pub(crate) fn root_store(
    native: &[CertificateDer<'static>],
    extra: &[CertificateDer<'static>],
) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let (_, skipped_native) = roots.add_parsable_certificates(native.iter().cloned());
    if skipped_native > 0 {
        tracing::debug!(skipped_native, "system certificates that could not be used");
    }
    let (_, skipped_extra) = roots.add_parsable_certificates(extra.iter().cloned());
    if skipped_extra > 0 {
        tracing::warn!(
            skipped_extra,
            "extra trusted certificates that could not be used"
        );
    }
    roots
}

fn build(
    native: &[CertificateDer<'static>],
    extra: &[CertificateDer<'static>],
) -> Result<Arc<ClientConfig>, rustls::Error> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(root_store(native, extra))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compiled_in_roots_are_always_present() {
        let roots = root_store(&[], &[]);
        assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
        assert!(
            roots.len() > 100,
            "the Mozilla list shrank to {}",
            roots.len()
        );
    }

    #[test]
    fn an_unparseable_certificate_is_skipped_rather_than_failing_the_store() {
        let garbage = CertificateDer::from(vec![0x30, 0x03, 0x01, 0x02, 0x03]);
        let both = [garbage];
        let roots = root_store(&both, &both);
        assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
    }

    #[test]
    fn a_configuration_builds_with_ring_named_explicitly() {
        // Built with ring in hand, so it works whether or not a process
        // default has been installed by the time it runs.
        let config = build(&[], &[]).expect("ring supports the default versions");
        assert!(config.crypto_provider().cipher_suites.len() > 1);
    }

    #[test]
    fn installing_the_provider_twice_is_harmless() {
        install_process_provider();
        install_process_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    #[tokio::test]
    async fn the_default_configuration_is_built_once_and_shared() {
        let first = client_config(&[]).await.expect("builds");
        let second = client_config(&[]).await.expect("builds");
        assert!(Arc::ptr_eq(&first, &second));
    }
}
