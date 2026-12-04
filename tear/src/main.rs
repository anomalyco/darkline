//! tear tests of the shared core (crates/*), the code every app runs: each test opens the real
//! thing for a trial, takes seeded, shrinkable sequences of actions against it and checks what a
//! person or an app would see after every step. A failure prints its shortest sequence and a
//! replay token.
//!
//! Build (agent-tools drives the CLI's mcp server: build it into the same target folder), then run
//! (on the M4 through scripts/m4-run.sh):
//!   cargo build --release -p reader-cli && cargo build --release --manifest-path tear/Cargo.toml
//!   tear test --host target/release/reader-tear --runs 500            # every test
//!   tear test --host target/release/reader-tear --test editing --plant-bug
//!   tear test --host target/release/reader-tear --test editing --replay tpbt1_…
//! The tear CLI: cargo install --locked --git ssh://git@github.com/anomalyco/tear tear-cli.

mod agent_tools;
mod common;
mod editing;
mod forms;
mod mobile;
mod reading;
mod redaction;
mod scan;
mod text;

fn main() {
    let tests = [editing::tests(), forms::tests(), mobile::tests(), redaction::tests(), text::tests(), agent_tools::tests(), reading::tests(), scan::tests()].into_iter().flatten().collect();
    if let Err(e) = tear_host::serve_tests(tests) {
        eprintln!("tear host: {e}");
        std::process::exit(1);
    }
}
