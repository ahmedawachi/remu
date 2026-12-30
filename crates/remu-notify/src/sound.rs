//! A short sound for something seen in the window itself, where no system
//! notification brings one of its own.
//!
//! The system's own sounds, so it is as loud as everything else there and
//! silent where its user has silenced it.

/// Plays it and returns at once. Not being able to is not worth more than a
/// line in the log.
#[cfg(target_os = "macos")]
pub fn chime() {
    use objc2_app_kit::NSSound;
    use objc2_foundation::ns_string;

    // The loudest thing a message may be, next to what its user is doing.
    const VOLUME: f32 = 0.35;
    match NSSound::soundNamed(ns_string!("Pop")) {
        Some(sound) => {
            sound.setVolume(VOLUME);
            if !sound.play() {
                tracing::debug!("the message sound is already playing");
            }
        }
        None => tracing::debug!("this Mac has no sound for a message"),
    }
}

#[cfg(target_os = "windows")]
pub fn chime() {
    use windows::core::w;
    use windows::Win32::Media::Audio::{
        PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT, SND_NOSTOP, SND_SYSTEM,
    };

    let how = SND_ALIAS | SND_ASYNC | SND_NODEFAULT | SND_NOSTOP | SND_SYSTEM;
    // SAFETY: the name is a constant that ends in a NUL and lives for as long
    // as the program, and an alias needs no module.
    let played = unsafe { PlaySoundW(w!("Notification.IM"), None, how) };
    if !played.as_bool() {
        tracing::debug!("Windows played no sound for the message");
    }
}

#[cfg(target_os = "linux")]
pub fn chime() {
    /// What plays it: the player that knows the desktop's sound theme first,
    /// then the ones that only know files.
    const PLAYERS: [&[&str]; 3] = [
        &["canberra-gtk-play", "--id=message-new-instant"],
        &["pw-play", FILE],
        &["paplay", FILE],
    ];
    const FILE: &str = "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga";

    let played = std::thread::Builder::new()
        .name("remu-chime".into())
        .spawn(|| {
            let played = PLAYERS.iter().any(|command| {
                std::process::Command::new(command[0])
                    .args(&command[1..])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
            });
            if !played {
                tracing::debug!("nothing here plays a sound for a message");
            }
        });
    if let Err(err) = played {
        tracing::debug!(%err, "no thread for the message sound");
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn chime() {}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "makes a sound on this computer"]
    fn hardware_plays_the_message_sound() {
        super::chime();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
