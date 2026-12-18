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

# Fetch the optional gate, local action adapter and its base explicitly.
install-kinglet:
    uv run --python 3.12 --with-requirements scripts/kinglet/action.txt scripts/kinglet/gate.py install --action

# Replay local model selection with simulated controls. No desktop interaction.
check-kinglet:
    uv run --offline --python 3.12 --with-requirements scripts/kinglet/action.txt scripts/kinglet/gate.py launch --action -- cargo test --locked --lib local_control_replay -- --ignored --nocapture

talk-kinglet: build
    uv run --offline --python 3.12 --with-requirements scripts/kinglet/action.txt scripts/kinglet/gate.py launch --action -- "${CARGO_TARGET_DIR:-target}/debug/hyprdrv" talk

talk-earlybird $root=env("HYPRDRV_EARLYBIRD_ROOT", env("HOME") + "/.local/share/ears/earlybird-29m"): build
    bash scripts/voice-fast.sh --earlybird "$root" "${CARGO_TARGET_DIR:-target}/debug/hyprdrv" talk

# Replay generated BGRA frames through the local motion sampler.
check-motion:
    cargo test --locked --lib window_stream::tests::replay_motion -- --ignored --nocapture

speech-check:
    cargo run --locked -- talk --check

guide:
    cargo run --locked -- guide

native-check:
    cargo run --locked -- guide --check

check-all:
    python3 -B -m unittest discover -s scripts/kinglet
    cargo fmt --check
    cargo check --workspace --all-targets --locked
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked
