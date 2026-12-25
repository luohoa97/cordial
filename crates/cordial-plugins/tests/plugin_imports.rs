//! A plugin cannot read a file by importing it. Deno checks no permission for an import it can see
//! in the source, so `sandbox::check_imports` has to.

use cordial_plugins::sandbox;
use std::path::{Path, PathBuf};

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
