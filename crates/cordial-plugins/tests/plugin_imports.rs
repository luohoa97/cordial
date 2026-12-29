//! A plugin cannot read a file by importing it. Deno checks no permission for an import it can see
//! in the source, so `sandbox::check_imports` has to.

use cordial_plugins::sandbox::{self, Sandbox};
use std::path::{Path, PathBuf};
use std::process::Command;

const SECRET: &str = "FAKE-LOGIN-TOKEN";

fn tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("cordial-imports-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("plugins/p")).unwrap();
    std::fs::write(root.join("cookies"), SECRET).unwrap();
    std::fs::write(root.join("cookies.json"), format!("{{\"a\":\"{SECRET}\"}}")).unwrap();
    root
}

fn check(root: &Path, source: &str) -> std::io::Result<()> {
    let entry = root.join("plugins/p/main.ts");
    std::fs::write(&entry, source).unwrap();
    sandbox::check_imports(&entry)
}

#[test]
fn an_import_from_outside_the_plugins_folder_is_refused() {
    if !sandbox::interpreter_present() {
        eprintln!("skipped: no deno");
        return;
    }
    let root = tree("outside");
    let absolute = root.join("cookies").display().to_string();
    std::os::unix::fs::symlink(root.join("cookies"), root.join("plugins/p/link.txt")).unwrap();
    let hostile = [
        r#"import c from "../../cookies" with { type: "text" }; console.log(c);"#.to_string(),
        r#"import c from "../../cookies.json" with { type: "json" }; console.log(c);"#.to_string(),
        r#"console.log(await import("../../cookies", { with: { type: "text" } }));"#.to_string(),
        r#"import c from "./link.txt" with { type: "text" }; console.log(c);"#.to_string(),
        format!(r#"import c from "file://{absolute}" with {{ type: "text" }}; console.log(c);"#),
        // As code: the syntax error would quote the file.
        r#"try { await import("../../cookies"); } catch (e) { console.log(e.message); }"#.to_string(),
        // Nested in an address that is itself no file.
        format!(
            r#"import c from "data:application/javascript,import%20c%20from%20%22file://{absolute}%22%20with%20%7Btype:%22text%22%7D;export%20default%20c;"; console.log(c);"#
        ),
    ];
    for source in &hostile {
        let refused = check(&root, source);
        assert!(refused.is_err(), "allowed: {source}");
        assert!(!refused.unwrap_err().to_string().contains(SECRET));
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_plugin_may_import_its_own_files() {
    if !sandbox::interpreter_present() {
        eprintln!("skipped: no deno");
        return;
    }
    let root = tree("inside");
    std::fs::write(root.join("plugins/p/lib.ts"), "export const v = 1;").unwrap();
    std::fs::write(root.join("plugins/p/words.txt"), "hello").unwrap();
    check(
        &root,
        r#"import { v } from "./lib.ts"; import w from "./words.txt" with { type: "text" }; console.log(v, w);"#,
    )
    .unwrap();
    // A plugin with a mistake in it still starts and reports it itself.
    check(&root, "this is not ( valid").unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// What passes the check above has to load, installed or in Developer mode, with `bwrap` or without.
#[test]
fn a_plugin_of_several_files_runs_in_every_sandbox() {
    if !sandbox::interpreter_present() {
        eprintln!("skipped: no deno");
        return;
    }
    let root = tree("several");
    std::fs::create_dir_all(root.join("plugins/p/lib")).unwrap();
    std::fs::write(root.join("plugins/p/lib/a.ts"), "export { v } from './b.ts';").unwrap();
    std::fs::write(root.join("plugins/p/lib/b.ts"), "export const v: number = 1;").unwrap();
    std::fs::write(root.join("plugins/p/words.txt"), "hello").unwrap();
    let source = r#"import { v } from "./lib/a.ts"; import w from "./words.txt" with { type: "text" };
        console.log(v, w);"#;
    check(&root, source).unwrap();
    let mut layers = vec![Sandbox::None];
    if sandbox::available() == Sandbox::Bubblewrap {
        layers.push(Sandbox::Bubblewrap);
    }
    for layer in layers {
        for reload in [false, true] {
            let out = first_line(sandbox::command(layer, &root.join("plugins/p/main.ts"), reload));
            assert_eq!(out, "1 hello\n", "{layer:?}, reload {reload}");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Then stopped, because `--watch` outlives the plugin.
fn first_line(mut command: Command) -> String {
    use std::io::BufRead;
    let mut child = command.stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    line
}

/// The `bwrap` layer alone, with `cat` standing in for a plugin that has escaped Deno: the
/// plugin's folder is there, cannot be written, and its links lead nowhere outside it.
#[test]
fn the_sandbox_shows_the_plugins_folder_and_not_what_its_links_name() {
    if sandbox::available() != Sandbox::Bubblewrap {
        eprintln!("skipped: no working bwrap");
        return;
    }
    let root = tree("links");
    let folder = root.join("plugins/p");
    std::fs::create_dir_all(root.join("plugins/other")).unwrap();
    std::fs::write(root.join("plugins/other/main.ts"), SECRET).unwrap();
    std::fs::write(folder.join("lib.ts"), "own file").unwrap();
    let host = root.join("cookies").display().to_string();
    for (name, to) in [
        ("inside", "lib.ts"),
        ("absolute", &host),
        ("relative", "../../cookies"),
        ("folder", &root.display().to_string()),
        ("proc", &format!("/proc/self/root{host}")),
    ] {
        std::os::unix::fs::symlink(to, folder.join(name)).unwrap();
    }
    let command = sandbox::command(Sandbox::Bubblewrap, &folder.join("main.ts"), false);
    let args: Vec<_> = command.get_args().collect();
    let sandbox_only = args.iter().position(|a| *a == "--chdir").expect("no --chdir");
    let run = |what: &[&str]| {
        let out = Command::new("bwrap").args(&args[..sandbox_only]).args(what).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    for own in ["/plugin/lib.ts", "/plugin/inside"] {
        assert_eq!(run(&["/usr/bin/cat", own]), "own file");
    }
    for other in [
        "/plugin/absolute",
        "/plugin/relative",
        "/plugin/folder/cookies",
        "/plugin/proc",
        "/plugin/../cookies",
        "/plugin/../other/main.ts",
        &host,
    ] {
        assert_eq!(run(&["/usr/bin/cat", other]), "", "{other} was readable");
    }
    run(&["/usr/bin/cp", "/usr/bin/true", "/plugin/lib.ts"]);
    run(&["/usr/bin/touch", "/plugin/new"]);
    assert_eq!(std::fs::read_to_string(folder.join("lib.ts")).unwrap(), "own file");
    assert!(!folder.join("new").exists());
    let _ = std::fs::remove_dir_all(&root);
}
