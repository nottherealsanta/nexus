//! Where the server's time goes (`perf.py`): request timings for each route, slow requests, and how late the
//! scheduler wakes a sleeping task. A stall names the requests in flight; Python's stack samples have no equivalent.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Recent durations kept for the percentiles of one route.
const WINDOW: usize = 512;
/// Slow requests and stalls kept.
const KEPT: usize = 200;
const LAG_TICK: Duration = Duration::from_millis(100);
const STALL_MS: f64 = 100.0;

#[derive(Default)]
struct Route {
    count: u64,
    errors: u64,
    total_ms: f64,
    max_ms: f64,
    bytes: u64,
    recent: VecDeque<f64>,
}

impl Route {
    fn json(&self, name: &str) -> Value {
        let mut ordered: Vec<f64> = self.recent.iter().copied().collect();
        ordered.sort_by(f64::total_cmp);
        let at = |q: f64| ordered.get(((q * ordered.len() as f64) as usize).min(ordered.len().saturating_sub(1)));
        let pct = |q: f64| round1(at(q).copied().unwrap_or(0.0));
        json!({"route": name, "count": self.count, "errors": self.errors,
               "mean_ms": round1(self.total_ms / self.count.max(1) as f64), "p50_ms": pct(0.5), "p95_ms": pct(0.95),
               "max_ms": round1(self.max_ms), "mean_bytes": self.bytes / self.count.max(1)})
    }
}

#[derive(Default)]
struct State {
    routes: BTreeMap<String, Route>,
    slow: VecDeque<Value>,
    inflight: BTreeMap<u64, (String, Instant, Option<String>)>,
    stalls: VecDeque<Value>,
    ticks: u64,
    max_late_ms: f64,
    late: [u64; 3],
    cpu: Option<(Instant, f64)>,
    cpu_percent: f64,
}

impl State {
    fn inflight(&self) -> Vec<Value> {
        let row = |(route, since, trace): &(String, Instant, Option<String>)| json!({"route": route, "open_ms": round1(since.elapsed().as_secs_f64() * 1000.0), "trace": trace});
        self.inflight.values().map(row).collect()
    }
}

pub struct Perf {
    pub slow_ms: f64,
    next: AtomicU64,
    state: Mutex<State>,
}

impl Default for Perf {
    fn default() -> Self {
        let slow_ms = std::env::var("NEXUS_PERF_SLOW_MS").ok().and_then(|v| v.parse().ok());
        Self { slow_ms: slow_ms.unwrap_or(250.0), next: AtomicU64::new(0), state: Mutex::default() }
    }
}

/// One request in flight; it leaves the report when dropped, however it ends.
pub struct Request<'a> {
    perf: &'a Perf,
    id: u64,
    started: Instant,
    cpu: f64,
    wait_seconds: Option<f64>,
}

/// A finished request's rounded wall and CPU milliseconds, as the `server-timing` header shows them.
pub struct Timing {
    pub ms: f64,
    pub cpu_ms: f64,
}

impl Drop for Request<'_> {
    fn drop(&mut self) {
        self.perf.state().inflight.remove(&self.id);
    }
}

pub fn round1(value: f64) -> f64 {
    (value * 10.0).round_ties_even() / 10.0
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

fn cpu_time(clock: libc::clockid_t) -> f64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is plain data the call fills; both CPU clocks exist on the targets here.
    let ok = unsafe { libc::clock_gettime(clock, &mut time) } == 0;
    if ok { time.tv_sec as f64 + time.tv_nsec as f64 * 1e-9 } else { 0.0 }
}

fn keep(rows: &mut VecDeque<Value>, row: Value) {
    if rows.len() == KEPT {
        rows.pop_front();
    }
    rows.push_back(row);
}

impl Perf {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn begin(&self, route: String, trace: Option<String>) -> Request<'_> {
        self.begin_with_wait(route, trace, None)
    }

    /// A request that waits by design: it is not called slow below its `wait` plus one second.
    pub fn begin_with_wait(&self, route: String, trace: Option<String>, wait_seconds: Option<f64>) -> Request<'_> {
        let (id, started) = (self.next.fetch_add(1, Ordering::Relaxed), Instant::now());
        self.state().inflight.insert(id, (route, started, trace));
        Request {
            perf: self,
            id,
            started,
            cpu: cpu_time(libc::CLOCK_THREAD_CPUTIME_ID),
            wait_seconds,
        }
    }

    pub fn end(&self, request: Request<'_>, status: u16, bytes: Option<usize>) -> Timing {
        let wall = request.started.elapsed().as_secs_f64() * 1000.0;
        // A handler may finish on another thread than it began on; what it spent there is not counted.
        let cpu = ((cpu_time(libc::CLOCK_THREAD_CPUTIME_ID) - request.cpu) * 1000.0).max(0.0).min(wall);
        let timing = Timing { ms: round1(wall), cpu_ms: round1(cpu) };
        let mut state = self.state();
        let Some((route, _, trace)) = state.inflight.get(&request.id).cloned() else { return timing };
        let stats = state.routes.entry(route.clone()).or_default();
        stats.count += 1;
        stats.errors += u64::from(status >= 500);
        stats.total_ms += wall;
        stats.max_ms = stats.max_ms.max(wall);
        stats.bytes += bytes.unwrap_or(0) as u64;
        if stats.recent.len() == WINDOW {
            stats.recent.pop_front();
        }
        stats.recent.push_back(wall);
        let slow_ms = match request.wait_seconds {
            Some(wait) => self.slow_ms.max(wait.max(0.0) * 1000.0 + 1000.0),
            None => self.slow_ms,
        };
        if wall >= slow_ms {
            tracing::warn!("slow request {route} {wall:.0} ms ({bytes:?} bytes, trace {trace:?})");
            let row = json!({"at": round3(nx_base::time::now()), "route": route, "status": status, "ms": timing.ms,
                             "cpu_ms": timing.cpu_ms, "bytes": bytes, "trace": trace});
            keep(&mut state.slow, row);
        }
        drop(state);
        timing
    }

    fn tick(&self, late_ms: f64) {
        let mut state = self.state();
        state.ticks += 1;
        state.max_late_ms = state.max_late_ms.max(late_ms);
        for (count, limit) in state.late.iter_mut().zip([100.0, 250.0, 1000.0]) {
            *count += u64::from(late_ms >= limit);
        }
        let (now, cpu) = (Instant::now(), cpu_time(libc::CLOCK_PROCESS_CPUTIME_ID));
        match state.cpu {
            Some((then, before)) if now - then >= Duration::from_secs(1) => {
                state.cpu_percent = round1(100.0 * (cpu - before) / (now - then).as_secs_f64());
                state.cpu = Some((now, cpu));
            }
            Some(_) => {}
            None => state.cpu = Some((now, cpu)),
        }
        if late_ms >= STALL_MS {
            let inflight = state.inflight();
            tracing::warn!("the scheduler stalled {late_ms:.0} ms; {} requests in flight", inflight.len());
            keep(
                &mut state.stalls,
                json!({"at": round3(nx_base::time::now()), "late_ms": round1(late_ms), "inflight": inflight}),
            );
        }
    }

    /// Measure until dropped.
    pub async fn watch(&self) {
        loop {
            let before = Instant::now();
            tokio::time::sleep(LAG_TICK).await;
            self.tick((before.elapsed().saturating_sub(LAG_TICK)).as_secs_f64() * 1000.0);
        }
    }

    pub fn json(&self, started: f64, turns: &nx_runtime::perf::Perf) -> Value {
        let state = self.state();
        let mut routes: Vec<(&String, &Route)> = state.routes.iter().collect();
        routes.sort_by(|a, b| b.1.total_ms.total_cmp(&a.1.total_ms));
        let tasks = tokio::runtime::Handle::try_current().ok().map(|handle| handle.metrics().num_alive_tasks());
        json!({
            "since": round3(started), "pid": std::process::id(), "slow_ms": self.slow_ms,
            "turn_start_slow_ms": turns.turn_start_slow_ms(), "cpu_percent": state.cpu_percent,
            "loop": {"ticks": state.ticks, "max_late_ms": round1(state.max_late_ms),
                     "late": {"100ms": state.late[0], "250ms": state.late[1], "1s": state.late[2]}, "tasks": tasks},
            "routes": routes.into_iter().map(|(name, route)| route.json(name)).collect::<Vec<_>>(),
            "slow": state.slow, "stalls": state.stalls, "slow_turn_starts": turns.slow_turn_starts(),
            "inflight": state.inflight(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_slow_requests_and_stalls_are_reported() {
        let perf = Perf { slow_ms: 0.0, ..Perf::default() };
        for status in [200, 500] {
            let request = perf.begin("GET /a".into(), Some("t1".into()));
            perf.end(request, status, Some(10));
        }
        drop(perf.begin("GET /dropped".into(), None));
        let open = perf.begin("POST /b".into(), None);
        for late in [1.0, 120.0, 1500.0] {
            perf.tick(late);
        }
        let turns = nx_runtime::perf::Perf::new();
        let report = perf.json(1.0, &turns);
        let route = &report["routes"][0];
        assert_eq!((&route["route"], &route["count"], &route["errors"]), (&json!("GET /a"), &json!(2), &json!(1)));
        assert_eq!((&route["mean_bytes"], &report["slow"][0]["trace"]), (&json!(10), &json!("t1")));
        assert_eq!(report["loop"]["late"], json!({"100ms": 2, "250ms": 1, "1s": 1}));
        assert_eq!(report["loop"]["max_late_ms"], 1500.0);
        assert_eq!(report["stalls"].as_array().unwrap().len(), 2);
        assert_eq!(report["stalls"][0]["inflight"][0]["route"], "POST /b");
        assert_eq!(report["inflight"].as_array().unwrap().len(), 1);
        drop(open);
        assert_eq!(perf.json(1.0, &turns)["inflight"], json!([]));
    }

    #[test]
    fn waiting_requests_are_not_slow_below_wait_plus_one_second_but_real_slowness_is_logged() {
        let perf = Perf { slow_ms: 0.0, ..Perf::default() };
        let request = perf.begin_with_wait("GET /api/channel/outbox".into(), None, Some(0.4));
        std::thread::sleep(Duration::from_millis(800));
        perf.end(request, 200, Some(1));
        let turns = nx_runtime::perf::Perf::new();
        assert!(perf.json(1.0, &turns)["slow"].as_array().unwrap().is_empty(), "below wait plus one second");

        let request = perf.begin_with_wait("GET /api/manager/message".into(), None, Some(0.4));
        std::thread::sleep(Duration::from_millis(1450));
        perf.end(request, 200, Some(1));
        let report = perf.json(1.0, &turns);
        assert_eq!(report["slow"].as_array().unwrap().len(), 1);
        assert_eq!(report["slow"][0]["route"], "GET /api/manager/message");
    }
}
