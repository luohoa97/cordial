//! The launch wrapper and custom environment variables (issue #259).
//!
//! A program in front of the client (`prime-run`, `obs-gamecapture`) and a few
//! `NAME=value` pairs, typed in Settings and applied by `launch.rs` for every
//! runtime (ADR-071). Both are text: what the user typed is what is stored, and
//! it is parsed here, at launch and again by the Settings row, so a hand-edited
//! `shell.json` is held to the same rules as the row.
//!
//! **No shell is involved anywhere.** The wrapper is split into words by
//! [`split_words`] and each word goes to `Command::arg`, the way `--join-url` is
//! (see `launch::spawn`). `;`, `&&` and `$(...)` are ordinary characters.

use std::path::Path;
use std::process::Command;

use cordial_shell::branding::BRAND_ENV;

use crate::shell_config::ShellConfig;

/// Names the launcher sets for correctness, and so cannot be overridden: where
/// the profile and the data roots live, the home the client resolves them from,
/// and the `PATH` the wrapper was looked up on. `CORDIAL_*` is refused as a
/// whole prefix because the shell owns the ones that matter (the profile lock,
/// the secret store, the session directory, every Settings switch) and a
/// shorter rule is one nobody has to look up. The one exception is
/// [`BRAND_ENV`], which changes a name and a picture and nothing that runs.
const RESERVED: &[&str] =
    &["HOME", "PATH", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR"];

/// What to put in front of the runtime and in its environment.
#[derive(Debug, Default, PartialEq)]
pub struct Extras {
    pub wrapper: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl Extras {
    /// A command that starts `program`, behind the wrapper if there is one.
    pub fn command(&self, program: &Path) -> Command {
        match self.wrapper.split_first() {
            Some((first, rest)) => {
                let mut c = Command::new(first);
                c.args(rest).arg(program);
                c
            }
            None => Command::new(program),
        }
    }

    /// Set the variables on `command`. Applied last, so they also override the
    /// non-reserved ones Cordial sets itself (`MANGOHUD_CONFIG`, say).
    pub fn apply_env(&self, command: &mut Command) {
        for (k, v) in &self.env {
            command.env(k, v);
        }
    }

    /// The wrapper as a prefix for the command line shown on the crash page.
    pub fn prefix(&self) -> String {
        self.wrapper.iter().map(|w| quote(w)).map(|w| w + " ").collect()
    }
}

fn quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Split like a POSIX shell would split a line into words: whitespace
/// separates, single quotes keep everything, double quotes keep everything but
/// honour `\"` and `\\`, and a backslash outside quotes escapes the next
/// character. Nothing is expanded.
pub fn split_words(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err("a single quote is never closed".into()),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => cur.push(c),
                            Some(c) => {
                                cur.push('\\');
                                cur.push(c);
                            }
                            None => return Err("a double quote is never closed".into()),
                        },
                        Some(c) => cur.push(c),
                        None => return Err("a double quote is never closed".into()),
                    }
                }
            }
            '\\' => {
                started = true;
                match chars.next() {
                    Some(c) => cur.push(c),
                    None => return Err("the text ends in a backslash".into()),
                }
            }
            c => {
                started = true;
                cur.push(c);
            }
        }
    }
    if started {
        words.push(cur);
    }
    Ok(words)
}

/// `NAME=value` words, with the reserved names refused.
pub fn parse_env(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for word in split_words(text)? {
        let Some((key, value)) = word.split_once('=') else {
            return Err(format!("{word:?} is not NAME=value"));
        };
        let valid = !key.is_empty()
            && !key.starts_with(|c: char| c.is_ascii_digit())
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(format!("{key:?} is not a usable variable name (letters, digits and underscores)"));
        }
        if (key.starts_with("CORDIAL_") && key != BRAND_ENV) || RESERVED.contains(&key) {
            return Err(format!(
                "{key} is set by Cordial and cannot be overridden here (refused: CORDIAL_*, {})",
                RESERVED.join(", ")
            ));
        }
        if value.contains('\0') {
            return Err(format!("the value of {key} contains a NUL byte"));
        }
        // The last of a repeated name wins, as it would on a shell line.
        out.retain(|(k, _)| k != key);
        out.push((key.to_string(), value.to_string()));
    }
    Ok(out)
}

/// The brand Settings asks for. The launcher needs it as well as the game, and
/// nothing else applies these variables to the launcher.
pub fn brand(config: &ShellConfig) -> Option<String> {
    let env = parse_env(&config.launch_env).ok()?;
    env.into_iter().find(|(key, _)| key == BRAND_ENV).map(|(_, value)| value)
}

/// Whether `name` is something `execvp` would start: a path that is an
/// executable file, or a name found in an executable file on `PATH`.
fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let runnable = |p: &Path| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if name.contains('/') {
        return runnable(Path::new(name));
    }
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| runnable(&d.join(name))))
}

/// Parse and check what Settings holds. An `Err` is a sentence for the user and
/// is what stops the launch: a wrapper that is not installed is reported by
/// name, never skipped (a game that quietly runs without `prime-run` is on the
/// wrong GPU with nothing to say so).
pub fn resolve(config: &ShellConfig) -> Result<Extras, String> {
    let wrapper = split_words(&config.launch_wrapper)
        .map_err(|e| format!("The launch wrapper in Settings is not valid: {e}."))?;
    if let Some(first) = wrapper.first() {
        if !on_path(first) {
            return Err(format!(
                "The launch wrapper {first:?} was not found on PATH, so Cordial did not start. Install it, or clear \
                 the launch wrapper in Settings."
            ));
        }
    }
    let env = parse_env(&config.launch_env)
        .map_err(|e| format!("The environment variables in Settings are not valid: {e}."))?;
    Ok(Extras { wrapper, env })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        split_words(s).unwrap()
    }

    #[test]
    fn words_split_the_way_a_shell_would_without_expanding() {
        assert_eq!(words("prime-run -v"), ["prime-run", "-v"]);
        assert_eq!(words("  a   'b c'  \"d e\" f\\ g "), ["a", "b c", "d e", "f g"]);
        assert_eq!(words(r#""say \"hi\"" ''"#), [r#"say "hi""#, ""]);
        // Nothing here is a shell construct.
        assert_eq!(words("a; rm -rf ~ && $(x) `y`"), ["a;", "rm", "-rf", "~", "&&", "$(x)", "`y`"]);
        assert!(words("").is_empty());
        assert!(split_words("'open").is_err());
        assert!(split_words("\"open").is_err());
        assert!(split_words("end\\").is_err());
    }

    #[test]
    fn env_takes_name_value_and_refuses_what_cordial_owns() {
        assert_eq!(
            parse_env("A=1 B='x y' C=").unwrap(),
            [("A".into(), "1".into()), ("B".into(), "x y".into()), ("C".into(), String::new())]
        );
        assert_eq!(parse_env("A=1 A=2").unwrap(), [("A".to_string(), "2".to_string())]);
        for refused in [
            "CORDIAL_PROFILE=x",
            "CORDIAL_SECRET_STORE=file",
            "XDG_DATA_HOME=/x",
            "XDG_CONFIG_HOME=/x",
            "HOME=/x",
            "PATH=/x",
        ] {
            let e = parse_env(refused).unwrap_err();
            assert!(e.contains(refused.split('=').next().unwrap()), "{e}");
        }
        let asked = |env: &str| brand(&ShellConfig { launch_env: env.into(), ..ShellConfig::default() });
        assert_eq!(asked("A=1 CORDIAL_BRAND=frostbite").as_deref(), Some("frostbite"));
        assert_eq!(asked("A=1"), None);
        assert!(parse_env("novalue").is_err());
        assert!(parse_env("1A=x").is_err());
        assert!(parse_env("A-B=x").is_err());
        // Overridable on purpose: the wrappers' own and the driver switches.
        assert!(parse_env("LD_PRELOAD=x __NV_PRIME_RENDER_OFFLOAD=1 MANGOHUD_CONFIG=fps").is_ok());
    }

    #[test]
    fn a_missing_wrapper_is_named_and_an_empty_setting_is_no_wrapper() {
        let mut config = ShellConfig::default();
        assert_eq!(resolve(&config).unwrap(), Extras::default());
        config.launch_wrapper = "cordial-no-such-wrapper -x".into();
        let e = resolve(&config).unwrap_err();
        assert!(e.contains("cordial-no-such-wrapper"), "{e}");
        config.launch_wrapper = "env FOO=1".into();
        assert_eq!(resolve(&config).unwrap().wrapper, ["env", "FOO=1"]);
    }

    #[test]
    fn the_wrapper_goes_in_front_as_arguments() {
        let extras = Extras { wrapper: vec!["env".into(), "A B".into()], env: vec![] };
        let c = extras.command(Path::new("/x/cordial-run"));
        assert_eq!(c.get_program(), "env");
        assert_eq!(c.get_args().collect::<Vec<_>>(), ["A B", "/x/cordial-run"]);
        assert_eq!(extras.prefix(), "env 'A B' ");
    }
}
