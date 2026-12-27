//! Browser control: the `browser_exec` and `browser_screenshot` tools run by the external browser-use process,
//! and everything Core does around them.

pub mod assets;
pub mod cdp;
pub mod discovery;
pub mod engines;
pub mod ext;
pub mod install;
pub mod launcher;
pub mod mcp;
pub mod page;
pub mod process;
mod py;
pub mod service;
pub mod snippets;
pub mod tools;
mod util;
