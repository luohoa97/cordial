//! A Deno installed inside the home directory must not bring the home directory into the plugin
//! sandbox: binding `~/.local` for `~/.local/bin/deno` would expose Cordial's profiles and login.
//!
//! **One test in its own file, because it sets `HOME` and `PATH`** process-wide. Everything
//! happens in a scratch home.

#![allow(unsafe_code)] // Tests set the environment, see ADR-036.

use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

use cordial_plugins::host::Plugin;
use cordial_plugins::sandbox::{self, Sandbox};

const SECRET: &str = "not-a-real-login-1f3a";

/// What `cat file` prints inside the sandbox a plugin would get, which is the
/// bwrap layer alone, without Deno's permissions on top.
fn read_inside(entry: &Path, file: &Path) -> String {
    let plugin = sandbox::command(Sandbox::Bubblewrap, entry, false);
    let args: Vec<_> = plugin.get_args().collect();
    let sandbox_only = args.iter().position(|a| *a == "--chdir").expect("no --chdir");
    let out = Command::new("bwrap").args(&args[..sandbox_only]).arg("/usr/bin/cat").arg(file).output().expect("bwrap");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_deno_inside_home_shows_the_plugin_nothing_else_there() {
    let real_deno =
        std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("deno")).find(|c| c.is_file()));
    let Some(real_deno) = real_deno.filter(|_| sandbox::available() == Sandbox::Bubblewrap) else {
        eprintln!("skipped: needs a working bwrap and a deno on PATH");
        return;
    };

    let scratch = std::env::temp_dir().join(format!("cordial-sandbox-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let home = scratch.join("home");
    let secret = home.join(".local/share/cordial/profiles/default/secret");
    std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
    std::fs::write(&secret, SECRET).unwrap();
    let entry = scratch.join("plugin/main.ts");
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
    std::fs::write(&entry, "console.log('plugin ran');\n").unwrap();

    let copy_to = |rel: &str| {
        let to = scratch.join(rel);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(&real_deno, &to).unwrap();
        to
    };
    let link = |from: &str, to: &Path| {
        let from = scratch.join(from);
        std::fs::create_dir_all(from.parent().unwrap()).unwrap();
        symlink(to, &from).unwrap();
    };
    copy_to("home/.local/bin/deno");
    copy_to("home/.deno/bin/deno");
    copy_to("home/.cargo/bin/deno");
    link("home/links/.local/bin/deno", &copy_to("home/apps/deno/bin/deno"));
    link("home/out/.local/bin/deno", &copy_to("opt/deno/bin/deno"));
    link("linked-home", &home);

    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_DATA_HOME", home.join(".local/share")) };
    let layouts = [
        ("home", "home/.local/bin"),
        ("home", "home/.deno/bin"),
        ("home", "home/.cargo/bin"),
        ("home", "home/links/.local/bin"),
        // A link under the home directory to an install outside it.
        ("home", "home/out/.local/bin"),
        // `$HOME` itself a link, as on an immutable distribution.
        ("linked-home", "linked-home/.local/bin"),
    ];
    // Collected rather than asserted one by one, so a failure names every
    // layout that leaks.
    let mut leaks = Vec::new();
    for (home_var, on_path) in layouts {
        // SAFETY: test only, see ADR-036.
        unsafe {
            std::env::set_var("HOME", scratch.join(home_var));
            std::env::set_var("PATH", format!("{}:/usr/bin", scratch.join(on_path).display()));
        }

        // The login, and a neighbour of `bin`, where `~/.cargo` for one keeps a token.
        let neighbour = scratch.join(on_path).with_file_name("token");
        std::fs::write(&neighbour, SECRET).unwrap();
        let through_home = scratch.join(home_var).join(".local/share/cordial/profiles/default/secret");
        for file in [&secret, &through_home, &neighbour] {
            if !read_inside(&entry, file).is_empty() {
                leaks.push(format!("{on_path}: read {}", file.strip_prefix(&scratch).unwrap().display()));
            }
        }

        let mut plugin = sandbox::command(Sandbox::Bubblewrap, &entry, false);
        let out = plugin.output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "plugin ran\n",
            "{on_path}: the plugin did not start: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        // And through the path the client takes, which asks first.
        drop(Plugin::spawn("scratch", &entry).unwrap_or_else(|e| panic!("{on_path}: {e}")));
    }

    leaks.dedup();
    assert!(leaks.is_empty(), "the plugin sandbox reads the home directory:\n{}", leaks.join("\n"));

    // Shims need their version manager and its directory, which the sandbox
    // does not show. Refused out loud, not started and not given more.
    let shim = scratch.join("home/shims/deno");
    std::fs::create_dir_all(shim.parent().unwrap()).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("PATH", format!("{}:/usr/bin", shim.parent().unwrap().display()));
    }
    for script in ["#!/bin/sh\nexec asdf exec deno \"$@\"\n", "#!/bin/sh\necho 2026.1.0 linux-x64\n"] {
        std::fs::write(&shim, script).unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let refused = Plugin::spawn("scratch", &entry).err().expect("a shim was reported as started").to_string();
        assert!(refused.contains("does not run in the plugin sandbox"), "{refused}");
        eprintln!("{refused}");
    }

    let _ = std::fs::remove_dir_all(&scratch);
}
