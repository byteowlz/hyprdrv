default:
    @just --list

build:
    cargo build --locked

demo:
    cargo run --locked -- demo

guide:
    cargo run --locked -- guide

native-check:
    cargo run --locked -- guide --check

check-all:
    cargo fmt --check
    cargo check --workspace --all-targets --locked
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked
