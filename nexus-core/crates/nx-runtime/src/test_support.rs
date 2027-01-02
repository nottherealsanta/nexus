//! Test helpers: a runtime on a fresh temporary database.

use std::sync::Arc;

use nx_store::{Store, bus::Bus, prepare_database};

use crate::Runtime;

pub fn new_runtime() -> Arc<Runtime> {
    let path = nx_testdir::dir().join("nexus.db");
    prepare_database(&path).expect("prepare database");
    let store = Store::open(&path).expect("open store");
    Runtime::new(store, Bus::default()).expect("runtime")
}
