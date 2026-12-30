//! The shared server against the crate's conformance harness, with a fake
//! backend: applying a real setting or quitting a real pump is the runtime's
//! business, and what is under test here is the protocol handling.

use super::*;
use cordial_protocol::conformance::{run_against_runtime, Link as ConfLink, Outcome, RuntimeOpts};
use std::sync::atomic::AtomicUsize;

const ID: &str = "test.runtime";

struct Fake {
    stops: AtomicUsize,
}

impl Backend for Fake {
    fn apply(&self, _update: &Update) -> Option<String> {
        None
    }
    fn current(&self) -> BTreeMap<String, Value> {
        BTreeMap::new()
    }
    fn declared(&self) -> BTreeMap<String, Applies> {
        cordial_protocol::settings::KEYS.iter().map(|k| (k.to_string(), Applies::Live)).collect()
    }
    fn stop(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }
    fn client(&self) -> ClientIdent {
        ClientIdent { name: "Roblox".into(), version: "9.9.9".into(), build: "test".into() }
    }
    fn runtime(&self) -> RuntimeIdent {
        RuntimeIdent { id: ID.into(), version: "0".into() }
    }
}

#[test]
fn the_conformance_harness_passes_against_the_shared_server() {
    // /tmp and a short name: `sun_path` holds 108 bytes.
    let root = std::env::temp_dir().join(format!("cordial-core-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("runtime").join(socket::session_id());
    let fake = Arc::new(Fake { stops: AtomicUsize::new(0) });
    let _server = serve_in(&dir, fake.clone()).expect("the server binds");
    let mut connect =
        || -> std::io::Result<ConfLink> { ConfLink::unix(socket::connect(&dir)?, Duration::from_secs(5)) };
    let opts = RuntimeOpts { manifest_id: Some(ID.to_string()), test_stop: true, ..RuntimeOpts::default() };
    let report = run_against_runtime(&mut connect, &opts);
    println!("{report}");
    assert!(report.ok(), "{report}");
    let skipped: Vec<_> =
        report.cases.iter().filter(|c| matches!(c.outcome, Outcome::Skip(_))).map(|c| c.name.as_str()).collect();
    assert_eq!(skipped, vec!["diagnostics.get"], "{report}");
    assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&root);
}
