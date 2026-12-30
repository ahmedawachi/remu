//! Writes and signs `update.json`, which tells every Remu out there that there
//! is a new version. Run where the release is published from, never in CI: the
//! private key has no business on a build server.
//!
//! ```text
//! cargo run -p remu-update --example release-manifest -- sign \
//!     --key ~/keys/remu-update --dir dist \
//!     --note "Sound from the other desk" --note "An installer for Windows" \
//!     --out update.json
//! ```
//!
//! The key file is 32 random bytes as 64 hex characters and a line break,
//! readable by nobody else:
//!
//! ```text
//! (umask 077; openssl rand -hex 32 > ~/keys/remu-update)
//! cargo run -p remu-update --example release-manifest -- public ~/keys/remu-update
//! ```
//!
//! What `public` prints belongs in `REMU_UPDATE_KEY` when a fork builds its
//! releases; see `src/key.rs`. A key that is not the one compiled in is
//! refused, because no Remu out there would believe it.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use ed25519_dalek::SigningKey;
use remu_update::manifest::{self, MACOS, WINDOWS};
use remu_update::{key, Found, Release, ReleaseFile, Version, MAX_MANIFEST_BYTES};
use sha2::{Digest, Sha256};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Parser)]
#[command(about = "Writes and signs the notice that there is a new Remu")]
struct Cli {
    #[command(subcommand)]
    what: What,
}

#[derive(Subcommand)]
enum What {
    /// Write update.json for the release files in a folder.
    Sign(Sign),
    /// Print the public half of a key file.
    Public { key: PathBuf },
    /// Read an update.json the way this build of Remu would, and say what it
    /// makes of it.
    Check { manifest: PathBuf },
}

#[derive(Args)]
struct Sign {
    /// The private key file. Without one, `--unsigned` has to be said.
    #[arg(
        long,
        required_unless_present = "unsigned",
        conflicts_with = "unsigned"
    )]
    key: Option<PathBuf>,
    /// Write it without a signature: only a Remu built without a key takes
    /// notice, and then only says that there is a newer version.
    #[arg(long)]
    unsigned: bool,
    /// The folder with the release files, named as the release workflow names
    /// them.
    #[arg(long)]
    dir: PathBuf,
    /// The folder under download/ they are published in. The version in their
    /// names if not given.
    #[arg(long)]
    folder: Option<String>,
    /// A line about what is new; repeat for more.
    #[arg(long = "note")]
    notes: Vec<String>,
    #[arg(long)]
    out: PathBuf,
}

fn main() {
    let done = match Cli::parse().what {
        What::Sign(args) => sign(args),
        What::Public { key } => read_key(&key).map(|key| println!("{}", public(&key))),
        What::Check { manifest } => check(&manifest),
    };
    if let Err(err) = done {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn sign(args: Sign) -> Result<()> {
    let key = args.key.as_deref().map(read_key).transpose()?;
    if let Some(key) = &key {
        if !key::keys().contains(&public(key).as_str()) {
            return Err(format!(
                "the public half of that key is {}, which is not one this build knows ({}). \
                 No Remu would accept the release.",
                public(key),
                match key::keys().as_slice() {
                    [] => "it knows none".to_owned(),
                    keys => keys.join(", "),
                }
            )
            .into());
        }
    }

    let (label, files) = release_files(&args.dir)?;
    // 0.4.0-dev.1a2b3c4 is the same Remu as 0.4.0: that is what its window
    // says and what the version it replaces is compared with.
    let numbers = label.split('-').next().unwrap_or_default();
    let version = Version::parse(numbers).ok_or("the file names carry no version")?;
    let release = Release {
        version,
        folder: args.folder.unwrap_or(label),
        notes: args.notes,
        files,
    };
    let text = manifest::write(&release, key.as_ref())?;
    // Through the reader every Remu uses, before anyone else sees it.
    let keys = if key.is_some() {
        key::keys()
    } else {
        Vec::new()
    };
    let found = manifest::read(text.as_bytes(), &keys)?;
    if found.version() != version {
        return Err("the notice does not read back as it was written".into());
    }
    fs::write(&args.out, &text)?;
    println!("{}: Remu {version}", args.out.display());
    for (system, file) in &release.files {
        println!("  {system:<8} {} ({} bytes)", file.name, file.size);
    }
    println!(
        "  {}",
        if key.is_some() {
            "signed, and read back with the key this build knows"
        } else {
            "NOT signed: a Remu that knows a key ignores it"
        }
    );
    Ok(())
}

fn check(path: &Path) -> Result<()> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    match manifest::read(&bytes, &key::keys())? {
        Found::Signed(release) => {
            println!("signed by a key this build knows");
            println!("{release:#?}");
        }
        Found::Unchecked(version) => {
            println!("Remu {version}; this build knows no key, so it only says so");
        }
    }
    Ok(())
}

/// The files a Remu updates itself from, and the version in their names.
fn release_files(dir: &Path) -> Result<(String, BTreeMap<String, ReleaseFile>)> {
    let shapes = [
        (MACOS, "Remu-", "-macos-universal.dmg"),
        (WINDOWS, "Remu-Setup-", ".exe"),
    ];
    let mut names: Vec<String> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    let mut label: Option<String> = None;
    let mut files = BTreeMap::new();
    for (system, start, end) in shapes {
        for name in &names {
            let Some(this) = name
                .strip_prefix(start)
                .and_then(|rest| rest.strip_suffix(end))
                .filter(|label| label.starts_with(|c: char| c.is_ascii_digit()))
            else {
                continue;
            };
            if files.contains_key(system) {
                return Err(format!("more than one file for {system} in {}", dir.display()).into());
            }
            if label.as_deref().is_some_and(|label| label != this) {
                return Err("the files are from different versions".into());
            }
            label = Some(this.to_owned());
            files.insert(system.to_owned(), describe(&dir.join(name), name)?);
        }
    }
    let label = label.ok_or_else(|| {
        format!(
            "no Remu-<version>-macos-universal.dmg or Remu-Setup-<version>.exe in {}",
            dir.display()
        )
    })?;
    Ok((label, files))
}

fn describe(path: &Path, name: &str) -> Result<ReleaseFile> {
    let mut hash = Sha256::new();
    let size = io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(ReleaseFile {
        name: name.to_owned(),
        size,
        sha256: hex::encode(hash.finalize()),
    })
}

fn public(key: &SigningKey) -> String {
    hex::encode(key.verifying_key().to_bytes())
}

/// Reads a key file. Nothing about its content is ever printed, in an error
/// either.
fn read_key(path: &Path) -> Result<SigningKey> {
    let mut file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = file.metadata()?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(format!(
                "others can read {}; make it yours alone first: chmod 600",
                path.display()
            )
            .into());
        }
    }
    let mut text = String::new();
    Read::by_ref(&mut file)
        .take(256)
        .read_to_string(&mut text)?;
    let hex = text.strip_suffix('\n').unwrap_or(&text);
    let mut seed = [0; 32];
    hex::decode_to_slice(hex, &mut seed).map_err(|_| {
        format!(
            "{} is not 64 hex characters and a line break",
            path.display()
        )
    })?;
    Ok(SigningKey::from_bytes(&seed))
}
