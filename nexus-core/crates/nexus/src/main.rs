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
    let code = cli::main(argv);
    std::process::exit(code);
}
