//! `test_bus_threadsafe` and the observer contract.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use nx_types::{EventSink, Publish};
use serde_json::json;

use crate::common::{block_on, env};

/// An observer that publishes and writes would deadlock if it ran where the commit runs.
#[tokio::test]
async fn an_observer_may_write_and_publish_even_when_the_commit_was_on_the_writer_thread() {
    let env = env();
    let (seen, events) = channel();
    let (bus, store) = (env.bus.clone(), env.store.clone());
    env.bus.observe(Arc::new(move |kind, data| {
        seen.send((kind.to_owned(), data["n"].as_i64())).unwrap();
        if kind == "note" && data["n"] == 1 {
            block_on(store.w(|db| db.set_preference("seen", Some("yes")))).unwrap();
            store.db().set_preference("also", Some("yes")).unwrap();
            bus.publish("echo", json!({"n": 9}), Publish::default()).unwrap();
            bus.flush_observers(); // returns at once from an observer
        }
    }));
    let inner = env.bus.clone();
    env.store.w(move |_| Ok(inner.publish("note", json!({"n": 1}), Publish::default()).unwrap())).await.unwrap();
    env.bus.apublish("note", json!({"n": 2}), Publish::default()).await.unwrap();
    let next = || events.recv_timeout(Duration::from_secs(5)).expect("the observer is not stuck");
    let mut got = [next(), next(), next()];
    assert_eq!(got[0], ("note".to_owned(), Some(1)));
    got.sort();
    assert_eq!(got.map(|(_, n)| n), [Some(9), Some(1), Some(2)]);
    env.bus.flush_observers();
    assert_eq!(env.store.db().preference("seen").unwrap().as_deref(), Some("yes"));
}

/// Commit order is delivery order whichever thread publishes, for subscribers and observers alike.
#[test]
fn concurrent_publishers_are_delivered_in_id_order() {
    let env = env();
    let (seen, observed) = channel();
    env.bus.observe(Arc::new(move |_, data| seen.send(data["n"].as_i64().unwrap()).unwrap()));
    let mut subscription = env.bus.open().unwrap();
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let env = &env;
            scope.spawn(move || {
                for n in 0..50 {
                    let to = Publish::session(&env.session);
                    let to = if n % 5 == 0 { to.live() } else { to };
                    env.bus.publish("note", json!({"n": thread * 100 + n}), to).unwrap();
                }
            });
        }
    });
    env.bus.flush_observers();
    let observed: Vec<i64> = observed.try_iter().collect();
    let delivered: Vec<_> = (0..200).map(|_| block_on(subscription.get()).unwrap()).collect();
    assert_eq!(delivered.iter().map(|e| e["data"]["n"].as_i64().unwrap()).collect::<Vec<_>>(), observed);
    let seqs: Vec<i64> = delivered.iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    assert_eq!(seqs, (seqs[0]..seqs[0] + 200).collect::<Vec<_>>());
    let ids: Vec<i64> = delivered.iter().filter_map(|e| e["id"].as_i64()).collect();
    assert_eq!(ids.len(), 160);
    assert!(ids.is_sorted());
}

/// A commit that fails reaches the caller and nothing is delivered.
#[test]
fn a_failed_commit_delivers_nothing() {
    let env = env();
    let mut subscription = env.bus.open().unwrap();
    rusqlite::Connection::open(env.dir.path().join("nexus.db"))
        .unwrap()
        .execute_batch("create trigger refuse before insert on event when new.type = 'bad' begin select raise(abort, 'disk says no'); end")
        .unwrap();
    let error = env.bus.publish("bad", json!({}), Publish::default()).unwrap_err();
    assert!(error.to_string().contains("disk says no"), "{error}");
    env.bus.publish("good", json!({}), Publish::default()).unwrap();
    assert_eq!(block_on(subscription.get()).unwrap()["type"], "good");
}
