//! Idempotent mutations.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard};

use nx_store::NewMutation;
use nx_types::CoreError;

use crate::Runtime;
use crate::common::{CoreResult, now};

/// Holds a key's mutation lock; the last user removes the entry.
pub struct MutationGuard {
    runtime: Arc<Runtime>,
    key: String,
    guard: Option<OwnedMutexGuard<()>>,
}

impl Drop for MutationGuard {
    fn drop(&mut self) {
        self.guard.take();
        release(&self.runtime, &self.key);
    }
}

fn release(runtime: &Runtime, key: &str) {
    let mut state = runtime.state();
    if let Some((_, users)) = state.mutation_locks.get_mut(key) {
        *users -= 1;
        if *users == 0 {
            state.mutation_locks.remove(key);
        }
    }
}

/// Gives back a waiter's count if it is cancelled before it holds the lock.
struct Waiting<'a>(&'a Runtime, &'a str, bool);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.2 {
            release(self.0, self.1);
        }
    }
}

impl Runtime {
    pub async fn mutation_lock(&self, key: &str) -> MutationGuard {
        // Count owners and waiters. An unlocked lock can still have a waiter scheduled to acquire it; eviction
        // based on "is it locked" alone races that handoff and can create two independent locks for one key.
        let lock = {
            let mut state = self.state();
            let entry = state.mutation_locks.entry(key.to_owned()).or_insert_with(|| (Arc::new(Mutex::new(())), 0));
            entry.1 += 1;
            entry.0.clone()
        };
        let mut waiting = Waiting(self, key, true);
        let guard = lock.lock_owned().await;
        waiting.2 = false;
        MutationGuard { runtime: self.shared(), key: key.to_owned(), guard: Some(guard) }
    }

    /// The stored acceptance for a key, or `None`; a different payload is a conflict.
    pub fn replay_mutation(&self, key: &str, fingerprint: &str) -> CoreResult<Option<Value>> {
        let Some(entry) = self.read_db(|db| db.mutation(key))? else {
            return Ok(None);
        };
        if entry["state"] == "resolved" && entry["expires"].as_f64().is_some_and(|at| at < now()) {
            // The deduplication guarantee has expired.
            self.write_db(|db| db.delete_mutation(key))?;
            return Ok(None);
        }
        let operation = entry["operation"].as_str().unwrap_or_default();
        let target = entry["target"].as_str().unwrap_or_default();
        let conflict = |message: String, code: &str| CoreError::Conflict {
            message,
            code: Some(code.into()),
            payload: json!({"key": key, "operation": operation, "target": target}).as_object().cloned(),
        };
        if entry["fingerprint"] != fingerprint {
            return Err(conflict(
                format!(
                    "idempotency key {} was already used for {operation} {target}; reusing a key for a different \
                     request is refused",
                    nx_base::compat::py_repr(key)
                ),
                "idempotency_key_reused",
            ));
        }
        if entry["state"] == "pending" {
            return Err(conflict(
                format!(
                    "keyed operation {operation} {target} has no recorded outcome; inspect the target before \
                     retrying with a new key"
                ),
                "mutation_outcome_unknown",
            ));
        }
        Ok(Some(entry))
    }

    pub fn record_mutation(&self, mutation: NewMutation) -> CoreResult<Value> {
        let lifetime = self.mutation_lifetime;
        self.write_db(|db| db.record_mutation(mutation, Some(lifetime)))
    }

    pub fn begin_external_mutation(
        &self,
        key: &str,
        fingerprint: &str,
        operation: &str,
        target: &str,
        resource: Option<&str>,
    ) -> CoreResult<Value> {
        self.write_db(|db| db.begin_mutation(key, fingerprint, operation, target, resource))
    }

    pub fn finish_external_mutation(
        &self,
        key: &str,
        status: i64,
        body: &Value,
        resource: Option<&str>,
    ) -> CoreResult<Value> {
        let lifetime = self.mutation_lifetime;
        self.write_db(|db| db.finish_mutation(key, status, Some(body), resource, Some(lifetime)))
    }

    pub fn discard_mutation(&self, key: &str) -> CoreResult<()> {
        self.write_db(|db| db.discard_mutation(key))
    }
}
