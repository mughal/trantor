//! Opening files and folders with the operating system. Spawns and returns
//! immediately; never waits on the launched program.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Open a file or folder with its default application.
pub fn open(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("{} is not there any more", path.display()));
    }
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("explorer.exe");
        c.arg(path);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(path);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open {}: {e}", path.display()))
}

/// Whether this system can show an "Open with" app chooser.
pub const CAN_OPEN_WITH: bool = cfg!(windows);

/// Let the user choose the app that opens a file (Windows "Open with").
pub fn open_with(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("{} is not there any more", path.display()));
    }
    if !CAN_OPEN_WITH {
        return open(path);
    }
    let mut cmd = Command::new("rundll32.exe");
    // rundll32 reads its own command line: the path goes unquoted after the
    // entry point, so it must not be quoted as a separate argument.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut arg = std::ffi::OsString::from("shell32.dll,OpenAs_RunDLL ");
        arg.push(path.as_os_str());
        cmd.raw_arg(arg);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not show Open with: {e}"))
}

/// Show a file selected in its folder (Explorer `/select`).
pub fn reveal(path: &Path) -> Result<(), String> {
    if cfg!(windows) {
        if !path.exists() {
            return Err(format!("{} is not there any more", path.display()));
        }
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path.as_os_str());
        Command::new("explorer.exe")
            .arg(arg)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("could not open Explorer: {e}"))
    } else {
        open(path.parent().unwrap_or(path))
    }
}

/// Native folder picker. Only available on Windows; elsewhere the user types
/// a path.
#[must_use]
pub fn pick_folder() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        rfd::FileDialog::new()
            .set_title("Choose a folder to index")
            .pick_folder()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Native folder picker for the user's own embedding model.
#[must_use]
pub fn pick_model_folder() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        rfd::FileDialog::new()
            .set_title("Choose the folder with model.onnx and tokenizer.json")
            .pick_folder()
    }
    #[cfg(not(windows))]
    {
        None
    }
}
