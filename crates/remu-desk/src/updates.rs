//! Keeping Remu up to date: asking whether there is a newer version, and, when
//! the user says so, fetching it and putting it in place.
//!
//! All of it runs on one thread of its own, apart from the engine: a slow
//! download must never be felt in a session. The app sends it orders and drains
//! its events once a frame, as it does with the engine.
//!
//! What may be installed is decided in `remu-update`: only what its signature
//! covers, never something older, and only over a copy that can be replaced.
//! Every other copy is told about the new version and shown the download page.

use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{Receiver, Sender};
use remu_session::https::{self, HttpsOptions};
use remu_update::mac::{self, Expected};
use remu_update::manifest::{MACOS, MAX_MANIFEST_BYTES, WINDOWS};
use remu_update::pending::{self, Pending};
use remu_update::windows::{self, Installed};
use remu_update::{Checked, Found, Incoming, Release, Version};
use tokio::sync::mpsc;

use crate::mac_setup::AppLocation;
use crate::store;

/// How long after its start Remu asks the first time. Not at once: there is a
/// relay to reach and a window to draw.
const FIRST: Duration = Duration::from_secs(15);
const DAILY: Duration = Duration::from_secs(24 * 60 * 60);
/// After a check that failed, because the network was not up yet, say.
const AGAIN: Duration = Duration::from_secs(60 * 60);
/// The longest sleep between looks at the clock. A computer that was asleep
/// for the night has not slept through its timers, only past them.
const NAP: Duration = Duration::from_secs(10 * 60);

/// How often a download says how far it is.
const PROGRESS: Duration = Duration::from_millis(100);

/// The version of this copy.
pub fn current() -> Version {
    // Cargo does not build a package whose version is not one.
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version::new(0, 0, 0))
}

/// Tells the helper of an update that led here that this copy is alive. First
/// thing, because macOS may ask for the keychain password before there is a
/// window; see [`remu_update::pending`].
pub fn starting() {
    pending::starting(&store::config_dir());
}

/// Where a download is kept until it has been installed.
pub(crate) fn downloads_dir() -> PathBuf {
    let own = std::env::var_os("REMU_CONFIG_DIR").is_some();
    directories::ProjectDirs::from("dev", "Remu", "Remu")
        .filter(|_| !own)
        .map_or_else(store::config_dir, |dirs| dirs.cache_dir().to_path_buf())
        .join("updates")
}

/// Where this copy of Remu came from, which decides who replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A `Remu.app` that will still be there tomorrow.
    MacApp(PathBuf),
    /// Run from the disk image, or from where macOS put it out of the way.
    DiskImage,
    /// Put there by Remu's installer.
    WindowsSetup(Installed),
    /// `remu.exe` out of the zip.
    Zip,
    AppImage,
    /// Built by hand, or packaged by somebody else.
    Elsewhere,
}

impl Origin {
    pub fn here(location: &AppLocation) -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        let appimage = std::env::var_os("APPIMAGE").is_some();
        Self::of(location, &exe, appimage, std::env::consts::OS)
    }

    fn of(location: &AppLocation, exe: &Path, appimage: bool, system: &str) -> Self {
        match (location, system) {
            (AppLocation::Installed(bundle), "macos") => Self::MacApp(bundle.clone()),
            (AppLocation::Transient(_), "macos") => Self::DiskImage,
            (_, "windows") => Installed::read(exe).map_or(Self::Zip, Self::WindowsSetup),
            _ if appimage => Self::AppImage,
            _ => Self::Elsewhere,
        }
    }

    /// Which of a release's files replaces this copy.
    fn file(&self) -> Option<&'static str> {
        match self {
            Self::MacApp(_) => Some(MACOS),
            Self::WindowsSetup(_) => Some(WINDOWS),
            Self::DiskImage | Self::Zip | Self::AppImage | Self::Elsewhere => None,
        }
    }
}

/// A newer version, as the user is told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub version: Version,
    /// What is new. Empty if nobody vouched for the notice.
    pub notes: Vec<String>,
    pub how: How,
}

/// Who puts it in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// Remu does, and `forgets` is whether macOS will ask for its permissions
    /// again afterwards.
    Remu { forgets: bool },
    /// The user does, from the download page, for this reason if there is one
    /// worth saying.
    ByHand(Option<&'static str>),
}

/// How far an update is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Step {
    #[default]
    Offered,
    Downloading {
        got: u64,
        size: u64,
    },
    /// Downloaded and checked; it waits for the session to be over.
    Ready,
    Installing,
    Failed(String),
}

/// How the last look at the website went.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Checking {
    #[default]
    NotYet,
    Now,
    /// At this time, in Unix milliseconds.
    Done(u64),
    Failed(String),
}

/// What the screens show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateUi {
    pub offer: Option<Offer>,
    pub step: Step,
    pub checking: Checking,
    /// "Not now": the card on Home stays away until the next start. Settings
    /// goes on saying that there is a newer version.
    pub put_off: bool,
}

impl UpdateUi {
    /// The card on Home. An update that was started is shown whatever was
    /// clicked before.
    pub fn on_home(&self) -> Option<&Offer> {
        let offer = self.offer.as_ref()?;
        (!self.put_off || self.step != Step::Offered).then_some(offer)
    }

    /// Whether nothing must be started on top of what is going on.
    pub fn busy(&self) -> bool {
        matches!(
            self.step,
            Step::Downloading { .. } | Step::Ready | Step::Installing
        )
    }
}

/// What the user can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Download it, install it, and open the new version.
    Update,
    Cancel,
    NotNow,
    CheckNow,
    DownloadPage,
}

/// What the worker has to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Checking,
    Checked {
        at: u64,
        offer: Option<Offer>,
    },
    CheckFailed(String),
    Progress {
        got: u64,
        size: u64,
    },
    /// Checked and on the disk. It is installed when the app says so.
    Downloaded,
    Cancelled,
    Failed(String),
    /// The new copy is in place and opens once this one is gone.
    Quit,
}

enum Order {
    /// Whether to look once a day.
    Daily(bool),
    Check,
    Download,
    Cancel,
    Install,
}

/// Everything the worker needs to know about this copy.
#[derive(Debug, Clone)]
pub struct Setup {
    pub origin: Origin,
    pub current: Version,
    pub keys: Vec<String>,
    pub site: String,
    pub web: HttpsOptions,
    /// The desk's own folder, for the notes in [`remu_update::pending`].
    pub notes: PathBuf,
    pub downloads: PathBuf,
}

impl Setup {
    pub fn here(location: &AppLocation) -> Self {
        Self {
            origin: Origin::here(location),
            current: current(),
            keys: remu_update::key::keys()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            site: remu_update::SITE.to_owned(),
            web: HttpsOptions::up_to(0),
            notes: store::config_dir(),
            downloads: downloads_dir(),
        }
    }
}

/// The app's end of the worker.
#[derive(Debug)]
pub struct Updater {
    orders: mpsc::UnboundedSender<Order>,
    events: Receiver<Event>,
}

impl Updater {
    /// `wake` is called whenever there is something to drain.
    pub fn start(setup: Setup, daily: bool, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (orders, inbox) = mpsc::unbounded_channel();
        let (outbox, events) = crossbeam_channel::unbounded();
        let worker = Worker {
            setup,
            daily,
            due: SystemTime::now() + FIRST,
            release: None,
            ready: None,
            events: outbox,
            wake: Arc::new(wake),
        };
        let spawned = std::thread::Builder::new()
            .name("remu-updates".into())
            .spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(worker.run(inbox)),
                    Err(err) => tracing::warn!(%err, "Remu will not look for updates"),
                }
            });
        if let Err(err) = spawned {
            tracing::warn!(%err, "Remu will not look for updates");
        }
        Self { orders, events }
    }

    fn order(&self, order: Order) {
        // A worker that is gone said so in the log when it went.
        let _ = self.orders.send(order);
    }

    pub fn daily(&self, on: bool) {
        self.order(Order::Daily(on));
    }

    pub fn check(&self) {
        self.order(Order::Check);
    }

    pub fn download(&self) {
        self.order(Order::Download);
    }

    pub fn cancel(&self) {
        self.order(Order::Cancel);
    }

    /// Only once [`Event::Downloaded`] has come, and never during a session.
    pub fn install(&self) {
        self.order(Order::Install);
    }

    pub fn drain(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }
}

struct Worker {
    setup: Setup,
    daily: bool,
    /// When to look next, by the clock on the wall.
    due: SystemTime,
    release: Option<Release>,
    ready: Option<Checked>,
    events: Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Worker {
    async fn run(mut self, mut orders: mpsc::UnboundedReceiver<Order>) {
        // Whatever an earlier update left. On Windows the installer may still
        // be on its way out; then it goes next time.
        let _ = std::fs::remove_dir_all(&self.setup.downloads);
        loop {
            let left = self
                .due
                .duration_since(SystemTime::now())
                .unwrap_or(Duration::ZERO);
            tokio::select! {
                order = orders.recv() => match order {
                    None => return,
                    Some(Order::Daily(on)) => self.set_daily(on),
                    Some(Order::Check) => self.check().await,
                    Some(Order::Download) => self.download(&mut orders).await,
                    Some(Order::Cancel) => {}
                    Some(Order::Install) => self.install().await,
                },
                () = tokio::time::sleep(left.min(NAP)), if self.daily => {
                    // A clock that was set back must not put it off for years.
                    if left.is_zero() || left > DAILY {
                        self.check().await;
                    }
                }
            }
        }
    }

    fn say(&self, event: Event) {
        if self.events.send(event).is_ok() {
            (self.wake)();
        }
    }

    fn set_daily(&mut self, on: bool) {
        // Switched on, it looks now: that is what the user wants to know.
        if on && !self.daily {
            self.due = SystemTime::now();
        }
        self.daily = on;
    }

    async fn check(&mut self) {
        self.say(Event::Checking);
        match self.look().await {
            Ok(offer) => {
                self.due = SystemTime::now() + DAILY;
                let at = crate::runtime::now_ms();
                self.say(Event::Checked { at, offer });
            }
            Err(why) => {
                tracing::info!(%why, "could not find out whether there is an update");
                self.due = SystemTime::now() + AGAIN;
                self.say(Event::CheckFailed(why));
            }
        }
    }

    async fn look(&mut self) -> Result<Option<Offer>, String> {
        let url = remu_update::manifest_url(&self.setup.site);
        let mut bytes = Vec::new();
        https::get(&url, &self.web(MAX_MANIFEST_BYTES), |piece| {
            bytes.extend_from_slice(piece);
            Ok(())
        })
        .await
        .map_err(sentence)?;
        let keys: Vec<&str> = self.setup.keys.iter().map(String::as_str).collect();
        let found = remu_update::manifest::read(&bytes, &keys).map_err(sentence)?;

        let version = found.version();
        if let Found::Signed(_) = found {
            // Somebody who can answer in the website's place cannot sign, but
            // could go on handing out an old notice after a version with a hole
            // in it was replaced.
            if pending::newest_seen(&self.setup.notes).is_some_and(|newest| version < newest) {
                return Err("The website offers an older version than it did before.".to_owned());
            }
            if let Err(err) = pending::remember_seen(&self.setup.notes, version) {
                tracing::warn!(%err, "could not note the newest version seen");
            }
        }
        if version <= self.setup.current {
            self.release = None;
            return Ok(None);
        }
        let (offer, release) = offer(found, &self.setup.origin);
        self.release = release;
        Ok(Some(offer))
    }

    fn web(&self, limit: u64) -> HttpsOptions {
        HttpsOptions {
            limit,
            ..self.setup.web.clone()
        }
    }

    async fn download(&mut self, orders: &mut mpsc::UnboundedReceiver<Order>) {
        self.ready = None;
        let fetched = {
            let mut fetch = pin!(self.fetch());
            let mut daily = None;
            let fetched = loop {
                tokio::select! {
                    done = &mut fetch => break Some(done),
                    order = orders.recv() => match order {
                        None | Some(Order::Cancel) => break None,
                        Some(Order::Daily(on)) => daily = Some(on),
                        // The rest makes no sense just now.
                        Some(Order::Check | Order::Download | Order::Install) => {}
                    },
                }
            };
            (fetched, daily)
        };
        if let Some(on) = fetched.1 {
            self.set_daily(on);
        }
        match fetched.0 {
            Some(Ok(checked)) => {
                self.ready = Some(checked);
                self.say(Event::Downloaded);
            }
            Some(Err(why)) => self.fail(why),
            None => self.say(Event::Cancelled),
        }
    }

    fn fail(&self, why: String) {
        tracing::warn!(%why, "the update failed");
        self.say(Event::Failed(why));
    }

    async fn fetch(&self) -> Result<Checked, String> {
        let (url, file) = self
            .setup
            .origin
            .file()
            .and_then(|system| self.release.as_ref()?.file(&self.setup.site, system))
            .ok_or("There is nothing to download for this copy.")?;
        // Before twenty megabytes for nothing.
        if let Origin::MacApp(bundle) = &self.setup.origin {
            mac::can_replace(bundle).map_err(|err| err.to_string())?;
        }
        let size = file.size;
        self.say(Event::Progress { got: 0, size });
        let mut incoming = Incoming::create(&self.setup.downloads, file).map_err(sentence)?;
        let mut got = 0;
        let mut told = Instant::now();
        https::get(&url, &self.web(size), |piece| {
            incoming.write(piece).map_err(io::Error::other)?;
            got += piece.len() as u64;
            if told.elapsed() >= PROGRESS {
                told = Instant::now();
                self.say(Event::Progress { got, size });
            }
            Ok(())
        })
        .await
        .map_err(sentence)?;
        self.say(Event::Progress { got: size, size });
        incoming.finish().map_err(sentence)
    }

    async fn install(&mut self) {
        // Held through all of it: on Windows that is what keeps the installer
        // from being swapped after it was checked.
        let (Some(checked), Some(release)) = (self.ready.take(), self.release.as_ref()) else {
            return self.fail("The download is gone. Try again.".to_owned());
        };
        let update = Pending {
            from: self.setup.current,
            to: release.version,
            kept: None,
            asks_again: None,
        };
        let notes = self.setup.notes.clone();
        let done = match self.setup.origin.clone() {
            Origin::MacApp(bundle) => {
                let work = move || {
                    let done = replace_app(checked.path(), &bundle, update, &notes);
                    drop(checked);
                    done
                };
                off_thread(work).await
            }
            Origin::WindowsSetup(installed) => {
                run_setup(&checked, installed, &update, &notes).await
            }
            _ => Err("This copy of Remu cannot replace itself.".to_owned()),
        };
        match done {
            Ok(()) => self.say(Event::Quit),
            Err(why) => self.fail(why),
        }
    }
}

async fn off_thread(
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(err) => Err(format!("The update stopped unexpectedly: {err}")),
    }
}

/// Puts the new `Remu.app` in place and starts the helper that opens it.
fn replace_app(
    image: &Path,
    bundle: &Path,
    mut update: Pending,
    notes: &Path,
) -> Result<(), String> {
    let want = Expected {
        identifier: remu_autostart::ID,
        version: update.to,
    };
    let staged = mac::stage(image, bundle, want).map_err(|err| err.to_string())?;
    update.kept = Some(staged.kept());
    update.asks_again = staged.asks_again();
    // Before the swap, so that a copy which starts in the middle of this, after
    // a power cut say, knows what the folder beside it is.
    pending::begin(notes, &update).map_err(|err| format!("The update could not start: {err}"))?;
    let swapped = staged.swap().map_err(|err| {
        pending::abandon(notes);
        err.to_string()
    })?;
    let helper = swapped
        .reopen_command(
            std::process::id(),
            &pending::pending_file(notes),
            &pending::running_file(notes),
        )
        .spawn();
    if let Err(err) = helper {
        // Nothing would open the new copy or watch over it.
        pending::abandon(notes);
        let undone = swapped.undo();
        return Err(match undone {
            Ok(()) => format!("Remu could not be reopened ({err}), so nothing was changed."),
            Err(_) => format!(
                "Remu {} is in place, but could not be opened ({err}). Quit Remu and open it \
                 again.",
                update.to
            ),
        });
    }
    Ok(())
}

/// Runs the installer over this copy. It asks this copy to quit when it is
/// ready to replace it, so if this returns at all something was in the way.
async fn run_setup(
    setup: &Checked,
    installed: Installed,
    update: &Pending,
    notes: &Path,
) -> Result<(), String> {
    pending::begin(notes, update).map_err(|err| format!("The update could not start: {err}"))?;
    let command = windows::install_command(setup.path(), installed);
    let ended = match tokio::process::Command::from(command).spawn() {
        Ok(mut child) => child.wait().await,
        Err(err) => Err(err),
    };
    pending::abandon(notes);
    match ended {
        Ok(status) => Err(windows::refusal(status.code())
            .unwrap_or("The new version is installed. Quit Remu and open it again.")
            .to_owned()),
        Err(err) => Err(format!("The installer could not be started: {err}")),
    }
}

/// What to tell the user about a newer version, and the release if Remu can
/// install it by itself.
fn offer(found: Found, origin: &Origin) -> (Offer, Option<Release>) {
    let version = found.version();
    let release = match found {
        Found::Signed(release) => release,
        Found::Unchecked(_) => {
            let offer = Offer {
                version,
                notes: Vec::new(),
                how: How::ByHand(None),
            };
            return (offer, None);
        }
    };
    let by_remu = origin
        .file()
        .is_some_and(|system| release.files.contains_key(system));
    let how = match origin {
        _ if by_remu => How::Remu {
            forgets: matches!(origin, Origin::MacApp(bundle) if mac::forgets_permissions(bundle)),
        },
        Origin::DiskImage => How::ByHand(Some(
            "This copy runs from the disk image, so it cannot replace itself. Drag the new one \
             into Applications.",
        )),
        Origin::Zip => How::ByHand(Some(
            "This copy came out of the zip and does not replace itself. The installer keeps your \
             ID, saved desks and settings, and updates by itself from then on.",
        )),
        Origin::AppImage => How::ByHand(Some(
            "Download the new AppImage and put it in the place of this one.",
        )),
        _ => How::ByHand(None),
    };
    let offer = Offer {
        version,
        notes: release.notes.clone(),
        how,
    };
    (offer, by_remu.then_some(release))
}

/// An error as the start of a sentence that ends.
fn sentence(err: impl std::fmt::Display) -> String {
    let text = err.to_string();
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    let text = format!("{}{}", first.unwrap_or_default(), chars.as_str());
    if text.ends_with('.') {
        text
    } else {
        format!("{text}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    use ed25519_dalek::SigningKey;
    use rand::RngCore;
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    use remu_update::manifest;
    use remu_update::ReleaseFile;
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const SETUP_EXE: &[u8] = &[7; 300_000];
    const NOTICE: &str = "/download/update.json";
    const FILE: &str = "/download/0.4.0/Remu-Setup-0.4.0.exe";

    /// The download site, with a key of its own.
    struct Site {
        web: HttpsOptions,
        url: String,
        key: SigningKey,
        files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        _runtime: tokio::runtime::Runtime,
    }

    impl Site {
        fn new() -> Self {
            let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            let key = KeyPair::generate().unwrap();
            let root = params.self_signed(&key).unwrap().der().clone();
            let issuer = Issuer::new(params, key);
            let key = KeyPair::generate().unwrap();
            let leaf = CertificateParams::new(vec!["localhost".to_owned()])
                .unwrap()
                .signed_by(&key, &issuer)
                .unwrap();
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![leaf.der().clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
                )
                .unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let files: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
            let served = Arc::clone(&files);
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            runtime.spawn(async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    let (acceptor, served) = (acceptor.clone(), Arc::clone(&served));
                    tokio::spawn(async move {
                        let mut tls = acceptor.accept(tcp).await.ok()?;
                        let mut request = Vec::new();
                        while !request.ends_with(b"\r\n\r\n") {
                            request.push(tls.read_u8().await.ok()?);
                        }
                        let request = String::from_utf8(request).ok()?;
                        let path = request.split(' ').nth(1)?.to_owned();
                        let body = served.lock().unwrap().get(&path).cloned();
                        let head = match &body {
                            Some(body) => {
                                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len())
                            }
                            None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(),
                        };
                        tls.write_all(head.as_bytes()).await.ok()?;
                        for piece in body.unwrap_or_default().chunks(64 * 1024) {
                            tls.write_all(piece).await.ok()?;
                            tls.flush().await.ok()?;
                            // Slow enough to be stopped half way.
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                        tls.shutdown().await.ok()
                    });
                }
            });
            let mut seed = [0; 32];
            rand::rngs::OsRng.fill_bytes(&mut seed);
            Self {
                web: HttpsOptions {
                    extra_roots: vec![root],
                    ..HttpsOptions::up_to(0)
                },
                url: format!("https://localhost:{port}"),
                key: SigningKey::from_bytes(&seed),
                files,
                _runtime: runtime,
            }
        }

        fn put(&self, path: &str, body: &[u8]) {
            let mut files = self.files.lock().unwrap();
            files.insert(path.to_owned(), body.to_vec());
        }

        /// Publishes a version whose only file is the Windows installer.
        fn publish(&self, version: Version, signed: bool) {
            let release = Release {
                version,
                folder: version.to_string(),
                notes: vec!["Sound from the other desk".to_owned()],
                files: [(
                    WINDOWS.to_owned(),
                    ReleaseFile {
                        name: format!("Remu-Setup-{version}.exe"),
                        size: SETUP_EXE.len() as u64,
                        sha256: hex::encode(Sha256::digest(SETUP_EXE)),
                    },
                )]
                .into(),
            };
            let notice = manifest::write(&release, signed.then_some(&self.key)).unwrap();
            self.put(NOTICE, notice.as_bytes());
            self.put(FILE, SETUP_EXE);
        }
    }

    const OLD: Version = Version::new(0, 3, 0);
    const NEW: Version = Version::new(0, 4, 0);
    const BY_SETUP: Origin = Origin::WindowsSetup(Installed::CurrentUser);

    /// A copy of Remu at version 0.3.0 that looks only when told to.
    struct Desk {
        updater: Updater,
        dir: tempfile::TempDir,
    }

    impl Desk {
        fn with(site: &Site, change: impl FnOnce(&mut Setup)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut setup = Setup {
                origin: BY_SETUP,
                current: OLD,
                keys: vec![hex::encode(site.key.verifying_key().to_bytes())],
                site: site.url.clone(),
                web: site.web.clone(),
                notes: dir.path().join("config"),
                downloads: dir.path().join("updates"),
            };
            change(&mut setup);
            Self {
                updater: Updater::start(setup, false, || {}),
                dir,
            }
        }

        fn new(site: &Site) -> Self {
            Self::with(site, |_| {})
        }

        /// The next event that is not about progress.
        fn next(&self) -> Event {
            loop {
                let event = self
                    .updater
                    .events
                    .recv_timeout(Duration::from_secs(20))
                    .expect("the worker says something");
                if !matches!(event, Event::Progress { .. }) {
                    return event;
                }
            }
        }

        fn check(&self) -> Event {
            self.updater.check();
            assert_eq!(self.next(), Event::Checking);
            self.next()
        }

        fn offer(&self) -> Option<Offer> {
            match self.check() {
                Event::Checked { offer, .. } => offer,
                other => panic!("{other:?}"),
            }
        }

        fn downloaded(&self) -> usize {
            std::fs::read_dir(self.dir.path().join("updates")).map_or(0, Iterator::count)
        }
    }

    #[test]
    fn a_newer_version_is_offered_downloaded_and_checked() {
        let site = Site::new();
        site.publish(NEW, true);
        let desk = Desk::new(&site);
        let offer = desk.offer().unwrap();
        assert_eq!(offer.version, NEW);
        assert_eq!(offer.notes, ["Sound from the other desk"]);
        assert_eq!(offer.how, How::Remu { forgets: false });
        assert_eq!(desk.downloaded(), 0, "nothing is fetched unasked");

        desk.updater.download();
        let mut last = 0;
        loop {
            match desk.updater.events.recv_timeout(Duration::from_secs(20)) {
                Ok(Event::Progress { got, size }) => {
                    assert!(got >= last && size == SETUP_EXE.len() as u64);
                    last = got;
                }
                other => {
                    assert_eq!(other, Ok(Event::Downloaded));
                    break;
                }
            }
        }
        let file = desk.dir.path().join("updates/Remu-Setup-0.4.0.exe");
        assert_eq!(std::fs::read(file).unwrap(), SETUP_EXE);
    }

    #[test]
    fn the_version_already_here_and_older_ones_are_not_offered() {
        let site = Site::new();
        for version in [OLD, Version::new(0, 2, 9)] {
            let desk = Desk::new(&site);
            site.publish(version, true);
            assert_eq!(desk.offer(), None, "{version}");
        }
    }

    #[test]
    fn an_old_notice_played_back_later_is_refused() {
        let site = Site::new();
        let desk = Desk::new(&site);
        site.publish(Version::new(0, 5, 0), true);
        assert!(desk.offer().is_some());
        // Properly signed, newer than this copy, and still not the newest.
        site.publish(NEW, true);
        assert!(matches!(desk.check(), Event::CheckFailed(why) if why.contains("older")));
        desk.updater.download();
        // What was offered before is what it still goes by.
        assert!(matches!(desk.next(), Event::Failed(_)));
    }

    #[test]
    fn what_remus_key_did_not_sign_is_not_even_mentioned() {
        let site = Site::new();
        let desk = Desk::with(&site, |setup| {
            setup.keys = vec![hex::encode(
                SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes(),
            )];
        });
        for signed in [true, false] {
            site.publish(NEW, signed);
            assert!(
                matches!(desk.check(), Event::CheckFailed(why) if why.contains("not signed")),
                "{signed}"
            );
        }
    }

    #[test]
    fn a_build_without_a_key_says_so_much_and_downloads_nothing() {
        let site = Site::new();
        site.publish(NEW, true);
        let desk = Desk::with(&site, |setup| setup.keys.clear());
        let offer = desk.offer().unwrap();
        assert_eq!(offer.version, NEW);
        assert!(offer.notes.is_empty(), "nobody vouched for them");
        assert_eq!(offer.how, How::ByHand(None));
        desk.updater.download();
        assert!(matches!(desk.next(), Event::Failed(_)));
        assert_eq!(desk.downloaded(), 0);
    }

    #[test]
    fn a_copy_nobody_installed_is_only_shown_the_way() {
        let site = Site::new();
        site.publish(NEW, true);
        for origin in [
            Origin::Zip,
            Origin::AppImage,
            Origin::DiskImage,
            Origin::Elsewhere,
        ] {
            let desk = Desk::with(&site, |setup| setup.origin = origin.clone());
            let offer = desk.offer().unwrap();
            assert!(matches!(offer.how, How::ByHand(_)), "{origin:?}");
            assert_eq!(offer.notes.len(), 1);
            desk.updater.download();
            assert!(matches!(desk.next(), Event::Failed(_)), "{origin:?}");
        }
    }

    #[test]
    fn a_file_that_was_swapped_on_the_way_is_thrown_away() {
        let site = Site::new();
        site.publish(NEW, true);
        let mut other = SETUP_EXE.to_vec();
        other[1234] = 0;
        for (body, word) in [
            (other, "not the file"),
            (SETUP_EXE[..1000].to_vec(), "stopped early"),
            ([SETUP_EXE, b"x"].concat(), "more than it should"),
        ] {
            site.put(FILE, &body);
            let desk = Desk::new(&site);
            assert!(desk.offer().is_some());
            desk.updater.download();
            match desk.next() {
                Event::Failed(why) => assert!(why.contains(word), "{why}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(desk.downloaded(), 0);
        }
    }

    #[test]
    fn a_download_can_be_stopped_and_started_again() {
        let site = Site::new();
        site.publish(NEW, true);
        let desk = Desk::new(&site);
        assert!(desk.offer().is_some());
        desk.updater.download();
        assert!(matches!(
            desk.updater.events.recv_timeout(Duration::from_secs(20)),
            Ok(Event::Progress { .. })
        ));
        desk.updater.cancel();
        assert_eq!(desk.next(), Event::Cancelled);
        assert_eq!(desk.downloaded(), 0);
        desk.updater.download();
        assert_eq!(desk.next(), Event::Downloaded);
    }

    #[test]
    fn a_website_that_cannot_be_read_is_no_reason_to_stop_asking() {
        let site = Site::new();
        let desk = Desk::new(&site);
        assert!(matches!(desk.check(), Event::CheckFailed(why) if why.contains("404")));
        site.publish(NEW, true);
        assert!(desk.offer().is_some());
    }

    #[test]
    fn switching_the_daily_look_on_looks_at_once() {
        let site = Site::new();
        site.publish(NEW, true);
        let desk = Desk::new(&site);
        desk.updater.daily(false);
        assert!(desk
            .updater
            .events
            .recv_timeout(Duration::from_millis(300))
            .is_err());
        desk.updater.daily(true);
        assert_eq!(desk.next(), Event::Checking);
        assert!(matches!(desk.next(), Event::Checked { offer: Some(_), .. }));
    }

    #[test]
    fn each_kind_of_copy_is_told_apart() {
        let app = PathBuf::from("/Applications/Remu.app");
        let exe = app.join("Contents/MacOS/remu");
        let here = |location: &AppLocation, exe: &Path, appimage, system| {
            Origin::of(location, exe, appimage, system)
        };
        assert_eq!(
            here(&AppLocation::Installed(app.clone()), &exe, false, "macos"),
            Origin::MacApp(app.clone())
        );
        assert_eq!(
            here(&AppLocation::Transient(app), &exe, false, "macos"),
            Origin::DiskImage
        );
        let loose = AppLocation::Loose;
        assert_eq!(here(&loose, &exe, false, "macos"), Origin::Elsewhere);
        assert_eq!(here(&loose, &exe, true, "linux"), Origin::AppImage);
        assert_eq!(here(&loose, &exe, false, "linux"), Origin::Elsewhere);
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("remu.exe");
        assert_eq!(here(&loose, &exe, false, "windows"), Origin::Zip);
        std::fs::write(dir.path().join(windows::MARKER), "all-users").unwrap();
        assert_eq!(
            here(&loose, &exe, false, "windows"),
            Origin::WindowsSetup(Installed::AllUsers)
        );
    }

    /// An installer that gives up, or that says it is done while this copy is
    /// still here. The real one ends with this copy being asked to quit.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_installer_that_leaves_this_copy_running_is_explained() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let update = Pending {
            from: OLD,
            to: NEW,
            kept: None,
            asks_again: None,
        };
        for (code, expected) in [(2, "cancelled"), (7, "could not close"), (0, "Quit Remu")] {
            let script = format!(
                "#!/bin/sh\nls '{}' > '{0}/seen'\nexit {code}\n",
                dir.path().display()
            );
            let path = dir.path().join("setup");
            std::fs::write(&path, &script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            let file = ReleaseFile {
                name: "setup".into(),
                size: script.len() as u64,
                sha256: hex::encode(Sha256::digest(&script)),
            };
            let checked = Checked::open(&path, &file).unwrap();
            let why = run_setup(&checked, Installed::CurrentUser, &update, dir.path())
                .await
                .unwrap_err();
            assert!(why.contains(expected), "{code}: {why}");
            let seen = std::fs::read_to_string(dir.path().join("seen")).unwrap();
            assert!(seen.contains("update-pending.json"), "while it ran");
            assert!(!pending::pending_file(dir.path()).exists(), "afterwards");
        }
    }

    #[test]
    fn an_update_is_shown_until_put_off_and_always_once_it_runs() {
        let mut update = UpdateUi::default();
        assert!(update.on_home().is_none());
        update.offer = Some(Offer {
            version: NEW,
            notes: Vec::new(),
            how: How::ByHand(None),
        });
        assert!(update.on_home().is_some());
        update.put_off = true;
        assert!(update.on_home().is_none());
        update.step = Step::Ready;
        assert!(update.on_home().is_some());
    }
}
