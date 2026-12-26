use std::sync::Arc;

use nx_config::ConfigFile;
use nx_types::CoreApi;

use super::autoarchive::{AutoArchive, DEFAULT_IDLE_SECONDS, SWEEP_INTERVAL_SECONDS, configured_idle_seconds};
use crate::testing::{TestClock, TestCore, TestEvents, TestHome, TestMcp};

#[tokio::test]
async fn configured_idle_seconds_reads_the_config_live() {
    let home = TestHome::new().await;
    let path = home.home.join("config.toml");
    let read = || configured_idle_seconds(Some(&ConfigFile::new(&path)));
    assert_eq!(read(), DEFAULT_IDLE_SECONDS);
    std::fs::write(&path, "[sessions]\nauto_archive_idle_seconds = 0\n").unwrap();
    assert_eq!(read(), 0.0);
    std::fs::write(&path, "[sessions]\nauto_archive_idle_seconds = 120\n").unwrap();
    assert_eq!(read(), 120.0);
    std::fs::write(&path, "[sessions]\nauto_archive_idle_seconds = -5\n").unwrap();
    assert_eq!(read(), DEFAULT_IDLE_SECONDS);
    std::fs::write(&path, "[sessions]\nauto_archive_idle_seconds = true\n").unwrap();
    assert_eq!(read(), DEFAULT_IDLE_SECONDS);
    std::fs::write(&path, "not toml ===").unwrap();
    assert_eq!(read(), DEFAULT_IDLE_SECONDS);
    // The live config is also read through ConfigFile::user (NEXUS10_HOME).
    std::fs::write(&path, "[sessions]\nauto_archive_idle_seconds = 30\n").unwrap();
    assert_eq!(configured_idle_seconds(None), 30.0);
}

#[tokio::test]
async fn sweep_uses_the_threshold_and_records_status() {
    let home = TestHome::new().await;
    let store = nx_store::Store::open(home.dir.path().join("nexus.db")).unwrap();
    let core = TestCore::new(store, TestEvents::new(), Arc::new(TestMcp::default()));
    let clock = TestClock::new(5000.0);
    let archive = AutoArchive::with(core.clone(), SWEEP_INTERVAL_SECONDS, clock.clock());
    core.state.lock().unwrap().stale = vec!["s1".into(), "s2".into()];
    let archived = archive.sweep(None, Some(60.0)).unwrap();
    assert_eq!(archived, vec!["s1", "s2"]);
    let status = archive.status();
    assert_eq!(status.last_sweep, Some(5000.0));
    assert_eq!(status.last_archived, vec!["s1", "s2"]);
    // An explicit older_than skips the config; now is stored as given.
    let archived = archive.sweep(Some(7000.0), Some(120.0)).unwrap();
    assert_eq!(archived.len(), 2);
    assert_eq!(archive.status().last_sweep, Some(7000.0));
    // The config threshold is passed through when older_than is None.
    std::fs::write(home.home.join("config.toml"), "[sessions]\nauto_archive_idle_seconds = 45\n").unwrap();
    let archived = archive.sweep_async(None, Some(10.0)).await.unwrap();
    assert_eq!(archived.len(), 2);
    let status = archive.status();
    assert_eq!(status.last_sweep, Some(5000.0));
    assert!(status.last_error.is_none());
    // Running an empty sweep clears last_archived.
    core.state.lock().unwrap().stale.clear();
    assert!(archive.sweep_async(Some(9000.0), Some(1.0)).await.unwrap().is_empty());
    assert!(archive.status().last_archived.is_empty());
    archive.stop().await;
}
