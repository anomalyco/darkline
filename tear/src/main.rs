//! tear tests of the shared core (crates/*), the code every app runs, and of the desktop updater's
//! decisions (apps/desktop/src/updater's protocol.rs and state.rs): each test opens the real
//! thing for a trial, takes seeded, shrinkable sequences of actions against it and checks what a
//! person or an app would see after every step. A failure prints its shortest sequence and a
//! replay token.
//!
//! selection reads pages of corpus/udhr_ar.pdf and attention.pdf (scripts/fetch-corpus.sh, in every
//! checkout's corpus; READER_CORPUS for another folder) and fails without them.
//!
//! Build (agent-tools drives the CLI's mcp server: build it into the same target folder), then run
//! (on the M4 through scripts/m4-run.sh):
//!   cargo build --release -p reader-cli && cargo build --release --manifest-path tear/Cargo.toml
//!   tear test --host target/release/reader-tear --runs 1000           # every test (the suite's count)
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
mod selection;
mod text;
mod updates;

fn main() {
    let tests = [editing::tests(), forms::tests(), mobile::tests(), redaction::tests(), text::tests(), agent_tools::tests(), reading::tests(), scan::tests(), selection::tests(), updates::tests()].into_iter().flatten().collect();
    if let Err(e) = tear_host::serve_tests(tests) {
        eprintln!("tear host: {e}");
        std::process::exit(1);
    }
}
