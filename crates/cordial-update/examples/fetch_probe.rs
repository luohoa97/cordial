//! Fetch the newest Roblox build a mirror offers, and say what it is.
//!
//! For triaging a `roblox_update.yml` report: which build is current, and what does it import
//! that the stub table does not know. Downloads into the directory you name and touches nothing
//! else. The signature check is `provider::obtain`'s; this example must not do its own.
//!
//! ```text
//! cargo run --release -p cordial-update --example fetch_probe -- /tmp/probe
//! ```
//!
//! `--newest` instead of a directory prints the version on offer and downloads nothing.
//!
//! Pair it with the symbol diff in AGENTS.md:
//!
//! ```text
//! readelf --dyn-syms -W <dir>/lib/x86_64/libroblox.so \
//!   | awk '$7=="UND" {print $8}' | sed 's/@.*//' | sort -u > /tmp/new.txt
//! cut -f2 docs/analysis/undefined-symbols.tsv | sort -u > /tmp/old.txt
//! comm -23 /tmp/new.txt /tmp/old.txt
//! ```

use cordial_update::provider::{self, Cancel, Progress, Want};

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--newest") {
        match provider::named("apkpure").expect("Cordial's own mirror").newest(&mut |_| {}) {
            Ok(v) => println!("{}", v.name),
            Err(e) => {
                eprintln!("no version: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let into = match std::env::args().nth(1) {
        Some(d) => std::path::PathBuf::from(d),
        None => {
            eprintln!("usage: fetch_probe <directory to download into> | --newest");
            std::process::exit(2);
        }
    };
    if let Err(e) = std::fs::create_dir_all(&into) {
        eprintln!("cannot create {}: {e}", into.display());
        std::process::exit(1);
    }

    let cancel = Cancel::new();
    // Only the mirror. `local` would happily hand back the APK already on this
    // machine, which is the one build we know about and the opposite of the
    // question being asked.
    let mut last = String::new();
    let got = provider::obtain(Some("apkpure"), Want::Newest, &cancel, &into, &mut |p| {
        let line = match p {
            Progress::Asking { provider } => format!("asking {provider}"),
            Progress::Fetching { file, done, total } => match total {
                Some(t) => format!("{file}: {done}/{t} bytes"),
                None => format!("{file}: {done} bytes"),
            },
            other => format!("{other:?}"),
        };
        // One line per state rather than per chunk; a progress bar here would
        // be output nobody reads in a log.
        if line.split(':').next() != last.split(':').next() {
            println!("  {line}");
        }
        last = line;
    });

    match got {
        Ok(o) => {
            println!("\nversion   {} (code {})", o.version.name, o.version.code);
            println!("provider  {}", o.provider);
            println!("signed by {}", o.certificate_sha256);
            for path in o.archives.distinct() {
                let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                println!("archive   {} ({size} bytes)", path.display());
            }
        }
        Err(e) => {
            eprintln!("\nno build obtained: {e:?}");
            std::process::exit(1);
        }
    }
}
