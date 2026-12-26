//! `test_store_threads`: the writer's order and transactions, read-only snapshots and what never waits for
//! what. The cases about HTTP routes and the turn loop belong to the server and runtime.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

use nx_store::Error;
use nx_types::{EventSink, Publish, Role};
use serde_json::json;

use crate::common::{block_on, env, text};

const PATIENCE: Duration = Duration::from_secs(5);

#[tokio::test]
async fn writes_run_in_call_order_and_are_seen_by_the_next_read() {
    let env = env();
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let jobs = (0..50).map(|n| {
        let order = order.clone();
        env.store.w(move |db| {
            order.lock().unwrap().push(n);
            db.set_preference("last", Some(&n.to_string()))
        })
    });
    for result in futures::future::join_all(jobs).await {
        result.unwrap();
    }
    assert_eq!(*order.lock().unwrap(), (0..50).collect::<Vec<_>>());
    assert_eq!(env.store.r(|db| db.preference("last")).await.unwrap().as_deref(), Some("49"));
    for n in 0..10 {
        let session = env.session.clone();
        env.store.w(move |db| db.append_message(&session, &text(Role::User, "m"), None, &[])).await.unwrap();
        let session = env.session.clone();
        let page = env.store.r(move |db| db.messages_page(&session, None, 100)).await.unwrap();
        assert_eq!(page["messages"].as_array().unwrap().len(), n + 1);
    }
}

#[tokio::test]
async fn a_failed_unit_rolls_back_every_write_in_it() {
    let env = env();
    let result: nx_store::Result<()> = env
        .store
        .w(|db| {
            db.transaction(|| {
                db.set_preference("a", Some("1"))?;
                db.set_preference("b", Some("2"))?;
                Err(Error::value("boom"))
            })
        })
        .await;
    assert!(result.is_err());
    assert_eq!(env.store.db().preference("a").unwrap(), None);
    assert_eq!(env.store.db().preference("b").unwrap(), None);
}

#[tokio::test]
async fn readers_are_read_only_and_see_one_snapshot() {
    let env = env();
    assert!(env.store.r(|db| db.set_preference("x", Some("y"))).await.is_err());
    let session = env.session.clone();
    assert!(env.store.r(move |db| db.append_message(&session, &text(Role::User, "no"), None, &[])).await.is_err());
    // The connection is still usable after the refused write.
    let (read, reading) = channel();
    let (written, wait) = channel();
    let session = env.session.clone();
    let reader = tokio::spawn({
        let store = env.store.clone();
        async move {
            store
                .r(move |db| {
                    let before = db.messages(&session)?.len();
                    read.send(()).unwrap();
                    wait.recv_timeout(PATIENCE).unwrap();
                    Ok((before, db.messages(&session)?.len()))
                })
                .await
        }
    });
    let store = env.store.clone();
    let session = env.session.clone();
    tokio::task::spawn_blocking(move || {
        reading.recv_timeout(PATIENCE).unwrap();
        store.db().append_message(&session, &text(Role::User, "during"), None, &[]).unwrap();
        written.send(()).unwrap();
    })
    .await
    .unwrap();
    assert_eq!(reader.await.unwrap().unwrap(), (0, 0));
}

/// While the writer thread is inside a transaction, reads and live events go on.
#[tokio::test]
async fn a_slow_write_does_not_hold_reads() {
    let env = env();
    let (entered, inside) = channel();
    let (release, gate) = channel::<()>();
    let mut write = Box::pin(env.store.w(move |db| {
        db.transaction(|| {
            db.set_preference("probe", Some("1"))?;
            entered.send(()).unwrap();
            gate.recv_timeout(PATIENCE).unwrap();
            Ok(())
        })
    }));
    assert!(futures::FutureExt::now_or_never(&mut write).is_none());
    inside.recv_timeout(PATIENCE).unwrap();
    assert_eq!(env.store.r(|db| db.preference("probe")).await.unwrap(), None, "not committed yet");
    assert_eq!(env.store.peek(|db| db.preference("probe")).unwrap(), None);
    assert!(env.store.protected_sessions_snapshot().is_ok(), "blocking reads do not panic inside a runtime");
    env.bus.publish("delta", json!({}), Publish::default().live()).unwrap();
    release.send(()).unwrap();
    write.await.unwrap();
    assert_eq!(env.store.peek(|db| db.preference("probe")).unwrap().as_deref(), Some("1"));
}

#[tokio::test]
async fn a_read_inside_this_threads_transaction_sees_its_own_writes() {
    let env = env();
    let db = env.store.db();
    db.transaction(|| {
        db.set_preference("own", Some("1"))?;
        assert_eq!(env.store.peek(|db| db.preference("own"))?.as_deref(), Some("1"));
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn a_cancelled_caller_does_not_drop_its_queued_write() {
    let env = env();
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    let (release, gate) = channel::<()>();
    let mut blocker = Box::pin(env.store.w(move |_| {
        gate.recv_timeout(PATIENCE).unwrap();
        Ok(())
    }));
    let mut job = Box::pin(env.store.w(move |_| {
        flag.store(true, Ordering::SeqCst);
        Ok(())
    }));
    assert!(futures::FutureExt::now_or_never(&mut blocker).is_none());
    assert!(futures::FutureExt::now_or_never(&mut job).is_none());
    drop(job);
    release.send(()).unwrap();
    blocker.await.unwrap();
    env.store.w(|_| Ok(())).await.unwrap();
    assert!(done.load(Ordering::SeqCst));
}

/// A writer unit holds the lock; `steps` takes it only for each store call, so others get in between.
#[tokio::test]
async fn a_writer_unit_holds_the_lock_and_steps_do_not() {
    let env = env();
    let other = env.store.clone();
    let contended = move || {
        let other = other.clone();
        std::thread::spawn(move || other.peek(|db| db.preference("unit")).unwrap()).join().unwrap()
    };
    let check = contended.clone();
    env.store
        .w(move |db| {
            db.set_preference("unit", Some("1"))?;
            assert_eq!(check().as_deref(), Some("1"), "autocommit writes are visible to a side reader");
            Ok(())
        })
        .await
        .unwrap();
    env.store
        .steps(move |store| {
            let other = store.clone();
            let free = std::thread::spawn(move || drop(other.db()));
            free.join().unwrap();
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn apublish_is_durable_on_return_and_delivered_in_id_order() {
    let env = env();
    let mut subscription = env.bus.open().unwrap();
    let writer = |base: i64| {
        let (bus, store, session) = (env.bus.clone(), env.store.clone(), env.session.clone());
        async move {
            for n in 0..20 {
                let event = bus.apublish("probe", json!({"n": base + n}), Publish::session(&session)).await.unwrap();
                let id = event["id"].as_i64().unwrap();
                assert_eq!(store.db().replay(id - 1, id, 1).unwrap()[0]["id"], id);
            }
        }
    };
    let sync = std::thread::spawn({
        let (bus, session) = (env.bus.clone(), env.session.clone());
        move || {
            for n in 0..20 {
                bus.publish("probe", json!({"n": 1000 + n}), Publish::session(&session)).unwrap();
            }
        }
    });
    tokio::join!(writer(0), writer(100));
    sync.join().unwrap();
    let mut seen = Vec::new();
    while seen.len() < 60 {
        seen.push(subscription.get().await.unwrap());
    }
    assert!(seen.iter().map(|e| e["id"].as_i64().unwrap()).is_sorted());
    let stored = env.events();
    assert_eq!(
        stored.iter().map(|e| &e["data"]).collect::<Vec<_>>(),
        seen.iter().map(|e| &e["data"]).collect::<Vec<_>>()
    );
}

#[test]
fn commits_never_checkpoint_and_the_checkpointer_truncates_a_large_wal_when_idle() {
    let env = env();
    let autocheckpoint = env.store.db().state_snapshot(None, 1).is_ok();
    assert!(autocheckpoint);
    for _ in 0..50 {
        env.publish("probe", json!({"pad": "x".repeat(4000)}), None);
    }
    let wal = env.dir.path().join("nexus.db-wal");
    let size = || std::fs::metadata(&wal).map_or(0, |m| m.len());
    assert!(size() > 100_000);
    env.store.set_wal_truncate(Some(10_000));
    let deadline = std::time::Instant::now() + PATIENCE;
    while size() > 0 && std::time::Instant::now() < deadline {
        block_on(async { std::thread::yield_now() });
    }
    assert_eq!(size(), 0);
}
