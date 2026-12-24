//! Translating a kept build's Metal shaders when it is installed, so the first
//! game does not do it. Rosemary does the work (`rosemary shaders`); this only
//! says where to point it and never lets a failure reach the install, because
//! the shaders are translated at use anyway.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Set to `0` to leave the shaders to be translated by the first game.
pub const VARIABLE: &str = "CORDIAL_SHADER_PRETRANSLATE";

/// Long enough for a slow machine to translate every shader, short enough that
/// a wedged GPU driver does not hold the install open.
const LIMIT: Duration = Duration::from_secs(15 * 60);

const NO_COMMAND: &str = "this Rosemary has no shaders command";

/// Where an app keeps what Rosemary translates.
fn resources(app: &Path) -> PathBuf {
    app.join("Contents").join("Resources")
}

/// The arguments of `rosemary` for `app`.
pub fn arguments(app: &Path) -> Vec<OsString> {
    vec!["shaders".into(), resources(app).into()]
}

pub fn enabled() -> bool {
    std::env::var_os(VARIABLE).is_none_or(|value| value != "0")
}

/// A silent `rosemary` with nothing to read.
fn command(rosemary: &Path) -> Command {
    let mut command = Command::new(rosemary);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // An AppImage without FUSE unpacks itself, as the runtime's own launch does.
    if std::env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_none() {
        command.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
    command
}

/// Run `rosemary shaders` on `app` and return its one-line summary.
///
/// Rosemary is asked for the command first. One without it (0.5.31) takes
/// `shaders` for a program to run, which makes a prefix in
/// `~/.local/share/rosemary` and opens a dialog asking to download the Darwin
/// base. `help` does neither.
pub fn pretranslate(rosemary: &Path, app: &Path) -> Result<String, String> {
    let could_not_run = |e| format!("could not run {}: {e}", rosemary.display());
    if !command(rosemary).args(["help", "shaders"]).status().map_err(could_not_run)?.success() {
        return Err(NO_COMMAND.into());
    }
    let mut child = command(rosemary).args(arguments(app)).stdout(Stdio::piped()).spawn().map_err(could_not_run)?;
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(_) => break,
            None if started.elapsed() > LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out".into());
            }
            None => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout);
    match output.status.success() {
        true => Ok(text.lines().next().unwrap_or("done").to_owned()),
        false => Err(format!("rosemary shaders {}", output.status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_names_the_apps_resources() {
        assert_eq!(
            arguments(Path::new("/b/RobloxPlayer.app")),
            vec![OsString::from("shaders"), OsString::from("/b/RobloxPlayer.app/Contents/Resources")]
        );
    }

    #[test]
    fn a_rosemary_without_the_command_is_not_asked_to_run_it() {
        // `false` stands for 0.5.31, whose `help shaders` fails.
        let app = Path::new("/b/x.app");
        assert_eq!(pretranslate(Path::new("/bin/false"), app), Err(NO_COMMAND.into()));
        assert_eq!(pretranslate(Path::new("/bin/true"), app), Ok("done".into()));
    }

    #[test]
    fn a_missing_rosemary_is_an_error_and_not_a_panic() {
        assert!(pretranslate(Path::new("/nonexistent/rosemary"), Path::new("/b/x.app")).is_err());
    }
}
