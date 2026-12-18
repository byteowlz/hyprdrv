default:
    @just --list

build:
    cargo build --locked

# Install a dedicated copy. The Finder app can keep running.
install-pi: build
    bash pi/install.sh "${CARGO_TARGET_DIR:-target}/debug/hyprdrv"

test-pi: build
    HYPRDRV_TEST_BIN="$(cd "${CARGO_TARGET_DIR:-target}/debug" && pwd)/hyprdrv" node pi/test.mjs

# Local, ad-hoc signed macOS application for Finder.
app: build
    mkdir -p target/hyprdrv.app/Contents/MacOS
    cp Info.plist target/hyprdrv.app/Contents/Info.plist
    cp "${CARGO_TARGET_DIR:-target}/debug/hyprdrv" target/hyprdrv.app/Contents/MacOS/hyprdrv
    mkdir -p target/hyprdrv.app/Contents/Resources
    cp src/material-symbols-Apache-2.0.txt target/hyprdrv.app/Contents/Resources/
    codesign --force --sign - target/hyprdrv.app
    codesign --verify --strict target/hyprdrv.app

talk:
    cargo run --locked -- talk

# Keep a dedicated streaming English eaRS engine warm while Talk is open.
talk-fast $model=env("HYPRDRV_MOONSHINE_MODEL", "../moonshine/test-assets/tiny-streaming-en"): build
    bash scripts/voice-fast.sh "$model" "${CARGO_TARGET_DIR:-target}/debug/hyprdrv" talk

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
