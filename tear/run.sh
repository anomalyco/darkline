#!/bin/bash
# tear/run.sh [TEAR TEST FLAGS...]: build the suite's host, and the CLI's mcp server agent_tools
# drives, into one target folder, then run tear test on the host with the tear CLI built from the
# revision tear/Cargo.toml pins for tear-host (a CLI from another revision may speak another
# protocol). The CLI installs once per revision into ~/.cache/tear-cli-<rev>/bin.
#   tear/run.sh --runs 1000                 # every test, the suite's count: ~10 min on the M4
#   tear/run.sh --test editing --runs 1000 --time 8m
#   tear/run.sh --test editing --plant-bug
#   tear/run.sh --test editing --replay tpbt1_…
# --progress (always on here) prints "tear: <test>: N/total runs, F failures, Ts" to stderr once a
# second. --time stops starting trials once the budget is spent, so a run ends inside a tool
# timeout; one it cut short says "(time budget reached)" and hasn't run the full count. The whole
# suite outlasts a 10-minute tool call: run it in the background, or a few tests per call with
# --time. On the M4: scripts/m4-run.sh tear/run.sh …
set -eu
cd "$(dirname "$0")/.."
export PATH=$HOME/.cargo/bin:$PATH
# tear/ is its own workspace: without one target folder its host would build into tear/target.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
# tear is private: fetch it with git, which has the machine's GitHub access (tear/.cargo only
# applies to cargo started inside tear/).
export CARGO_NET_GIT_FETCH_WITH_CLI=true
rev=$(sed -n 's/^tear-host = .*rev = "\([0-9a-f]*\)".*/\1/p' tear/Cargo.toml)
tear=$HOME/.cache/tear-cli-${rev:0:7}/bin/tear
[ -x "$tear" ] || cargo install --locked --git ssh://git@github.com/anomalyco/tear --rev "$rev" --root "$HOME/.cache/tear-cli-${rev:0:7}" tear-cli
cargo build --release --locked -p reader-cli
cargo build --release --locked --manifest-path tear/Cargo.toml
exec "$tear" test --host "$CARGO_TARGET_DIR/release/reader-tear" --progress "$@"
