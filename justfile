default:
    @just --list

build:
    cargo build --locked

# Local, ad-hoc signed macOS application for Finder.
app: build
    mkdir -p target/hyprdrv.app/Contents/MacOS
    cp Info.plist target/hyprdrv.app/Contents/Info.plist
    cp "${CARGO_TARGET_DIR:-target}/debug/hyprdrv" target/hyprdrv.app/Contents/MacOS/hyprdrv
    codesign --force --sign - target/hyprdrv.app
    codesign --verify --strict target/hyprdrv.app

talk:
    cargo run --locked -- talk

speech-check:
    cargo run --locked -- talk --check

guide:
    cargo run --locked -- guide

native-check:
    cargo run --locked -- guide --check

check-all:
    cargo fmt --check
    cargo check --workspace --all-targets --locked
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked
