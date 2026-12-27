//! The behavior of the Python browser tests (`tests/test_browser*.py`), against a fake browser-use (the Python
//! fixture in a real process), a fake CDP, a fake engine script and local HTTP servers.

mod ext;
mod install;
mod launch;
mod page;
mod process;
mod snippets;
mod support;
