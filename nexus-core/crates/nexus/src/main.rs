//! The `nexus` command: the terminal-client entry (`entry.rs`), the Core CLI (`cli.rs`), the daemon, its HTTP
//! client, doctor, update, migrate and pair.

mod argparse;
mod cli;
mod client;
mod daemon;
mod doctor;
mod entry;
mod error;
mod flows;
mod logging;
mod migrate;
mod pair;
mod perf;
mod render;
#[cfg(test)]
mod test_support;
mod update;

/// Large answers are millions of small allocations. macOS's allocator keeps their pages after they are freed (1.7 GB
/// held for 150 MB in use, and asking for them back did nothing); this one returns them.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    let argv: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    // The daemon keeps the default: a lost log pipe must not look like a clean stop.
    if argv.first().is_none_or(|command| command != "serve") {
        quiet_broken_pipe();
    }
    let code = cli::main(argv);
    std::process::exit(code);
}

/// `nexus models | head -1`: `println!` panics once the reader has gone; end quietly with 0, as Python does. Not
/// done by resetting SIGPIPE, which the processes this one starts would inherit.
fn quiet_broken_pipe() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info.payload().downcast_ref::<String>();
        if message.is_some_and(|m| m.starts_with("failed printing to stdout") && m.contains("Broken pipe")) {
            std::process::exit(0);
        }
        report(info);
    }));
}
