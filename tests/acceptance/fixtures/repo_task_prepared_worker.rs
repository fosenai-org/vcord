//! Test harness compiled against an unchanged historical native library.
//! The handshake only delays publish; production prepare/publish do all work.
use crate::{checkpoint_prepare, work_selection::Selection};
use std::{env, fs, path::PathBuf, time::{Duration, Instant}};

#[test]
fn historical_prepared_writer() {
    let path = |key| PathBuf::from(env::var_os(key).expect(key));
    let prefix = path("CORD_PLG_SELECTION_TEST_PREFIX");
    let workspace = path("CORD_PLG_SELECTION_TEST_WORKSPACE");
    let fields = fs::read(path("CORD_PLG_SELECTION_TEST_FIELDS")).unwrap();
    let work_id = env::var("CORD_PLG_SELECTION_TEST_WORK_ID").ok();
    let prepared = checkpoint_prepare::prepare_for_work(
        &prefix, &workspace, &fields, true, None, None,
        Selection::parse(work_id.as_deref()).unwrap(),
    ).unwrap();
    fs::write(path("CORD_PLG_SELECTION_TEST_READY"), b"prepared\n").unwrap();
    let gate = path("CORD_PLG_SELECTION_TEST_GATE");
    let since = Instant::now();
    while !gate.exists() {
        assert!(since.elapsed() < Duration::from_secs(40), "publisher gate timeout");
        std::thread::sleep(Duration::from_millis(10));
    }
    let value = match prepared.publish(&prefix, "2026-11-08T00:00:00Z", "registration_test") {
        Ok(value) => serde_json::json!({"ok":true,"result":value}),
        Err(error) => serde_json::json!({"ok":false,"error":error}),
    };
    println!("SELECTION_RESULT={value}");
}
