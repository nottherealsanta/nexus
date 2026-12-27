//! The daemon's log: warnings and errors on stderr (daemon.log), laid out as Python's
//! `%(asctime)s %(levelname)s %(name)s: %(message)s`, with any fields after the message.

use std::fmt::{Debug, Write as _};
use std::io::Write as _;

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span;
use tracing::{Event, Level, Metadata, Subscriber};

/// Warnings from our own crates; errors from anyone.
fn wanted(target: &str, level: &Level) -> bool {
    let krate = target.split("::").next().unwrap_or(target);
    *level == Level::ERROR || (*level == Level::WARN && (krate == "nexus" || krate.starts_with("nx_")))
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: String,
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        // Writing to a String fails only if `value` does; the line then keeps what was written.
        let _ = match field.name() {
            "message" => write!(self.message, "{value:?}"),
            name => write!(self.rest, " {name}={value:?}"),
        };
    }
}

fn line(event: &Event<'_>, now: f64) -> String {
    let mut fields = Fields::default();
    event.record(&mut fields);
    let metadata = event.metadata();
    let level = if *metadata.level() == Level::ERROR { "ERROR" } else { "WARNING" };
    format!(
        "{},{:03} {level} {}: {}{}\n",
        nx_base::time::local_strftime("%Y-%m-%d %H:%M:%S", now),
        (now.fract() * 1000.0) as u32,
        metadata.target(),
        fields.message,
        fields.rest,
    )
}

/// Spans are never enabled, so only `event` sees anything.
struct Sink<W>(W);

impl<W: Fn(&Event<'_>) + Send + Sync + 'static> Subscriber for Sink<W> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && wanted(metadata.target(), metadata.level())
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::WARN)
    }

    fn event(&self, event: &Event<'_>) {
        (self.0)(event);
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

/// Install the daemon's log for the whole process; a second call changes nothing.
pub fn configure_logging() {
    let _ = tracing::subscriber::set_global_default(Sink(|event: &Event<'_>| {
        // One write per event keeps lines whole; a lost log must not stop the daemon.
        let _ = std::io::stderr().write_all(line(event, nx_base::time::now()).as_bytes());
    }));
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn warnings_of_our_crates_and_all_errors_are_logged_as_python_lays_them_out() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = lines.clone();
        let capture = Sink(move |event: &Event<'_>| seen.lock().unwrap().push(line(event, 1_700_000_000.042_5)));
        tracing::subscriber::with_default(capture, || {
            tracing::warn!(target: "nx_server::perf", "slow request {} ms", 334);
            tracing::error!(target: "hyper::proto", code = 7, error = %"gone", "connection failed");
            tracing::warn!(target: "hyper::proto", "a dependency's warning");
            tracing::warn!(target: "nexus_other", "not ours");
            tracing::info!(target: "nexus::daemon", "too quiet");
        });
        let stamp = nx_base::time::local_strftime("%Y-%m-%d %H:%M:%S", 1_700_000_000.0);
        assert_eq!(
            *lines.lock().unwrap(),
            [
                format!("{stamp},042 WARNING nx_server::perf: slow request 334 ms\n"),
                format!("{stamp},042 ERROR hyper::proto: connection failed code=7 error=gone\n"),
            ]
        );
    }
}
