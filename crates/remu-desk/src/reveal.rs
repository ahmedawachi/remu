//! Showing a file where it is, in the system's own file manager.

use std::path::Path;
use std::process::Command;

/// The command that opens a window on the folder `path` is in. On macOS and
/// Windows the file is chosen in it; Linux has no way to ask for that which
/// every desktop knows, so there it is only the folder.
///
/// `path` ends in a name another computer had a say in. It goes to the program
/// as one argument, never through a shell.
fn command(path: &Path) -> Command {
    #[cfg(target_os = "macos")]
    {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-R").arg(path);
        open
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let mut explorer = Command::new("explorer.exe");
        // Explorer reads its command line itself and wants the quotes around
        // the path alone. No file name holds a quote on Windows.
        explorer.raw_arg(format!("/select,\"{}\"", path.display()));
        explorer
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let mut open = Command::new("xdg-open");
        open.arg(path.parent().unwrap_or(path));
        open
    }
}

/// Opens the folder `path` is in, without waiting for it.
pub fn show_in_folder(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "it has been moved or deleted",
        ));
    }
    let mut manager = command(path).spawn()?;
    // Somebody has to be told that it ended, or it stays on the system's books.
    std::thread::spawn(move || manager.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostile_name_stays_one_argument() {
        let path = std::env::temp_dir().join("report; rm -rf ~ & calc.pdf");
        let command = command(&path);
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        #[cfg(target_os = "macos")]
        assert_eq!(args, ["-R".to_owned(), path.display().to_string()]);
        #[cfg(target_os = "windows")]
        assert_eq!(args, [format!("/select,\"{}\"", path.display())]);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        assert_eq!(args, [std::env::temp_dir().display().to_string()]);
    }

    #[test]
    fn a_file_that_is_gone_is_said_to_be() {
        let gone = std::env::temp_dir().join("remu-no-such-file");
        let err = show_in_folder(&gone).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }
}
