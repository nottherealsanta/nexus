//! Runtime browser and workspace/session surfaces ported from `runtime.py`.

use std::path::Path;
use nx_types::CoreError;

use crate::Runtime;

impl Runtime {
    /// Refuse a move into a worktree while Core is deleting it.
    pub(crate) fn check_removing_worktree(&self, directory: &Path) -> Result<(), CoreError> {
        let target = nx_types::resolve_path(directory);
        if self.state().removing_worktrees.iter().any(|root| target.starts_with(root)) {
            return Err(CoreError::bad_request(format!(
                "{target} is inside a worktree being deleted; wait for deletion to finish"
            )));
        }
        Ok(())
    }
}
