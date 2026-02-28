# README command snippets for snips.

# snips-start: rustup_target
rustup target add wasm32-wasip2
# snips-end: rustup_target

# snips-start: demo_run
cargo run -p demo -- run demo/examples/success.rs
# snips-end: demo_run

# snips-start: failure_paths
cargo run -p demo -- run demo/examples/compile_error.rs
cargo run -p demo -- run demo/examples/trap.rs
# snips-end: failure_paths

# snips-start: cache_commands
cargo run -p demo -- cache info
cargo run -p demo -- cache reset
# snips-end: cache_commands
