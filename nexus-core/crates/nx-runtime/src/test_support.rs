//! Test helpers: a runtime on a fresh temporary database.

use std::sync::Arc;

use nx_store::{Store, bus::Bus, prepare_database};

use crate::Runtime;

pub fn new_runtime() -> Arc<Runtime> {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("nexus.db");
    prepare_database(&path).expect("prepare database");
    let store = Store::open(&path).expect("open store");
    let runtime = Runtime::new(store, Bus::default()).expect("runtime");
    // Kept until the test process ends; the store holds the file open anyway.
    std::mem::forget(dir);
    runtime
}
