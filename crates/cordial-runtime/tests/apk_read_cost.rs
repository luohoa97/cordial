//! What one asset costs to read from the APK through the three calls the engine
//! makes (`AAssetManager_open`, `AAsset_getBuffer`, `AAsset_close`), each name
//! once so every read misses the cache. Needs a real APK:
//!
//! ```text
//! CORDIAL_BENCH_APK=/path/to/base.apk \
//!   cargo test -p cordial-runtime --test apk_read_cost -- --ignored --nocapture
//! ```

use std::path::PathBuf;
use std::time::Instant;

use cordial_runtime::android::asset;

fn apk() -> Option<PathBuf> {
    std::env::var_os("CORDIAL_BENCH_APK").map(PathBuf::from)
}

#[test]
#[ignore = "needs a real Roblox APK in CORDIAL_BENCH_APK"]
fn reading_the_menu_chrome_out_of_the_apk() {
    let Some(apk) = apk() else {
        panic!("set CORDIAL_BENCH_APK to a Roblox APK");
    };
    asset::set_apk(&apk).expect("set_apk");

    let names: Vec<String> = asset::apk_asset_names()
        .expect("central directory")
        .into_iter()
        .filter(|n| n.starts_with("content/textures/ui/"))
        .collect();
    assert!(!names.is_empty(), "no UI textures in this APK");

    // The first read pays for whatever one-off indexing the implementation
    // does, and quoting it separately is the point: before the change there
    // was no one-off, because every read re-indexed.
    let started = Instant::now();
    let mut bytes = 0usize;
    let mut first = None;
    for name in &names {
        let at = Instant::now();
        match asset::probe(name) {
            Ok(n) => bytes += n,
            Err(e) => panic!("{name}: {e}"),
        }
        if first.is_none() {
            first = Some(at.elapsed());
        }
    }
    let total = started.elapsed();

    // Every name again, all now cached, so this is the floor the cache
    // provides and the thing that must not have regressed.
    let cached_start = Instant::now();
    for name in &names {
        asset::probe(name).expect("cached read");
    }
    let cached = cached_start.elapsed();

    println!(
        "apk-read-cost: {} names, {} bytes\n\
         apk-read-cost:   first read      {:?}\n\
         apk-read-cost:   cold total      {:?}  ({:.3} ms/asset)\n\
         apk-read-cost:   warm total      {:?}  ({:.3} ms/asset)",
        names.len(),
        bytes,
        first.unwrap(),
        total,
        total.as_secs_f64() * 1000.0 / names.len() as f64,
        cached,
        cached.as_secs_f64() * 1000.0 / names.len() as f64,
    );
}
