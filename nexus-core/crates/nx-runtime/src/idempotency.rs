//! runtime.py 619-680: idempotent mutations.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard};

use nx_store::NewMutation;
use nx_types::CoreError;

use crate::Runtime;

/// Holds one idempotency key for a mutation; dropping it releases the key and its bookkeeping count.
pub struct MutationGuard<'a> {
    runtime: &'a Runtime,
    key: String,
    _guard: OwnedMutexGuard<()>,
}

impl Drop for MutationGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.runtime.state();
        let done = match state.mutation_locks.get_mut(&self.key) {
            Some((_, remaining)) => {
                *remaining = remaining.saturating_sub(1);
                *remaining == 0
            }
            None => false,
        };
        if done {
            state.mutation_locks.remove(&self.key);
        }
    }
}

fn conflict(message: String, code: &str, payload: Value) -> CoreError {
    CoreError::Conflict { message, code: Some(code.into()), payload: payload.as_object().cloned() }
}

impl Runtime {
    /// One lock per key; owners and waiters are counted so an unlocked lock still scheduled to hand off is not
    /// evicted (eviction on `closed`/`locked` alone can create two independent locks for the same key).
    pub async fn mutation_lock(&self, key: &str) -> MutationGuard<'_> {
        let lock = {
            let mut state = self.state();
            let (lock, users) = state
                .mutation_locks
                .get(key)
                .cloned()
                .unwrap_or_else(|| (Arc::new(Mutex::new(())), 0));
            state.mutation_locks.insert(key.to_string(), (lock.clone(), users + 1));
            lock
        };
        let guard = lock.lock_owned().await;
        MutationGuard { runtime: self, key: key.to_string(), _guard: guard }
    }

    /// The stored acceptance for a key, or None; a different payload is a conflict.
    pub fn replay_mutation(&self, key: &str, fingerprint: &str) -> Result<Option<Value>, CoreError> {
        let entry = self.store.peek(|db| db.mutation(key)).map_err(store_error)?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or_default();
        if entry["state"].as_str() == Some("resolved")
            && let Some(expires) = entry["expires"].as_f64()
            && expires < now
        {
            // The deduplication guarantee has expired.
            self.store.peek(|db| db.delete_mutation(key)).map_err(store_error)?;
            return Ok(None);
        }
        let operation = entry["operation"].as_str().unwrap_or_default().to_owned();
        let target = entry["target"].as_str().unwrap_or_default().to_owned();
        if entry["fingerprint"].as_str() != Some(fingerprint) {
            return Err(conflict(
                format!(
                    "idempotency key '{key}' was already used for {operation} {target}; reusing a key for a different request is refused"
                ),
                "idempotency_key_reused",
                json!({"key": key, "operation": operation, "target": target}),
            ));
        }
        if entry["state"].as_str() == Some("pending") {
            return Err(conflict(
                format!(
                    "keyed operation {operation} {target} has no recorded outcome; inspect the target before retrying with a new key"
                ),
                "mutation_outcome_unknown",
                json!({"key": key, "operation": operation, "target": target}),
            ));
        }
        Ok(Some(entry))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_mutation(
        &self,
        key: &str,
        fingerprint: &str,
        operation: &str,
        target: &str,
        status: Option<i64>,
        body: Value,
        turn_id: Option<&str>,
        resource: Option<&str>,
    ) -> Result<Value, CoreError> {
        let lifetime = self.mutation_lifetime;
        let mutation = NewMutation {
            key: key.into(),
            fingerprint: fingerprint.into(),
            operation: operation.into(),
            target: target.into(),
            status,
            body: Some(body),
            turn_id: turn_id.map(str::to_owned),
            resource: resource.map(str::to_owned),
            ..Default::default()
        };
        self.store.peek(|db| db.record_mutation(mutation, Some(lifetime))).map_err(store_error)
    }

    pub fn begin_external_mutation(
        &self,
        key: &str,
        fingerprint: &str,
        operation: &str,
        target: &str,
        resource: Option<&str>,
    ) -> Result<Value, CoreError> {
        self.store.peek(|db| db.begin_mutation(key, fingerprint, operation, target, resource)).map_err(store_error)
    }

    pub fn finish_external_mutation(
        &self,
        key: &str,
        status: i64,
        body: &Value,
        resource: Option<&str>,
    ) -> Result<Value, CoreError> {
        let lifetime = self.mutation_lifetime;
        self.store
            .peek(|db| db.finish_mutation(key, status, Some(body), resource, Some(lifetime)))
            .map_err(store_error)
    }

    pub fn discard_mutation(&self, key: &str) -> Result<(), CoreError> {
        self.store.peek(|db| db.discard_mutation(key)).map_err(store_error)
    }
}

fn store_error(error: nx_store::Error) -> CoreError {
    CoreError::Internal(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::new_runtime;

    #[tokio::test]
    async fn replay_round_trip_and_conflicts() {
        let runtime = new_runtime();
        assert!(runtime.replay_mutation("k", "fp").unwrap().is_none());
        runtime.record_mutation("k", "fp", "session.create", "p1", Some(200), json!({"ok": true}), None, None).unwrap();
        let entry = runtime.replay_mutation("k", "fp").unwrap().unwrap();
        assert_eq!(entry["body"]["ok"], true);
        let Err(error) = runtime.replay_mutation("k", "other") else { panic!("expected conflict") };
        match error {
            CoreError::Conflict { code, payload, .. } => {
                assert_eq!(code.as_deref(), Some("idempotency_key_reused"));
                let payload: &Map<String, Value> = payload.as_ref().unwrap();
                assert_eq!(payload["key"], "k");
                assert_eq!(payload["operation"], "session.create");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        runtime.begin_external_mutation("p", "fp", "worktree.create", "w1", None).unwrap();
        match runtime.replay_mutation("p", "fp") {
            Err(CoreError::Conflict { code, .. }) => assert_eq!(code.as_deref(), Some("mutation_outcome_unknown")),
            other => panic!("unexpected: {other:?}"),
        }
        runtime.discard_mutation("p").unwrap();
        assert!(runtime.replay_mutation("p", "fp").unwrap().is_none());
    }

    #[tokio::test]
    async fn mutation_lock_serializes_and_releases() {
        let runtime = new_runtime();
        let first = runtime.mutation_lock("k").await;
        assert!(runtime.state().mutation_locks.contains_key("k"));
        drop(first);
        assert!(!runtime.state().mutation_locks.contains_key("k"));
        let _second = runtime.mutation_lock("k").await;
        assert_eq!(runtime.state().mutation_locks["k"].1, 1);
    }
}
