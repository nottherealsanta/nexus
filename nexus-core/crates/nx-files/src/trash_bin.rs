//! `send2trash`: the `trash` crate, which uses NSFileManager on macOS and the freedesktop trash on Linux.
//!
//! Chosen over calling the platform directly: the freedesktop layout (per-volume trash, `.trashinfo`, name
//! collisions) is the bulk of the work and the crate is maintained; its default features are off.

use std::path::Path;

pub fn send(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let result = {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut context = trash::TrashContext::default();
        // The default asks Finder through AppleScript, which needs an automation permission.
        context.set_delete_method(DeleteMethod::NsFileManager);
        context.delete(path)
    };
    #[cfg(not(target_os = "macos"))]
    let result = trash::delete(path);
    result.map_err(|error| error.to_string())
}
