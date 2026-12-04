mod deepgram_transcription 'crates/deepgram-transcription/justfile'

default:
    @just --list

# Prepare development dependencies
setup:
    rustup component add clippy rustfmt llvm-tools-preview
    command -v cargo-llvm-cov >/dev/null || cargo install --locked cargo-llvm-cov
    cargo fetch --locked

run *args:
    cargo run --package deepgram-transcribe-cli --locked --bin deepgram-transcribe -- {{ args }}

run-ai *args:
    AGENT=1 cargo run --package deepgram-transcribe-cli --locked --bin deepgram-transcribe -- {{ args }}

build:
    cargo build --package deepgram-transcribe-cli --locked --release --bin deepgram-transcribe
    mkdir -p bin
    cp target/release/deepgram-transcribe bin/deepgram-transcribe

[private]
_test:
    mkdir -p .tmp
    TMPDIR="$PWD/.tmp" cargo test --package deepgram-transcribe-cli --locked --all-targets

[private]
_lint:
    cargo fmt --package deepgram-transcribe-cli -- --check
    cargo clippy --package deepgram-transcribe-cli --locked --all-targets -- -D warnings

coverage:
    mkdir -p .tmp
    TMPDIR="$PWD/.tmp" cargo llvm-cov --package deepgram-transcribe-cli --exclude-from-report deepgram-transcription --locked --all-targets --fail-under-lines 90

doc:
    RUSTDOCFLAGS='-D warnings' cargo doc --package deepgram-transcribe-cli --locked --no-deps

check: _lint _test coverage doc
    just deepgram_transcription check

[private]
_fmt:
    cargo fmt --package deepgram-transcribe-cli -- --check

test: _test
    just deepgram_transcription test

lint: _lint
    just deepgram_transcription lint

fmt: _fmt
    just deepgram_transcription fmt-check

# Remove ignored, reinstallable outputs and expired scratch files
clean:
    #!/bin/sh
    set -eu
    git config --no-includes --file .cleanup --list >/dev/null
    targets=$(git config --no-includes --file .cleanup --get-all clean.path) || test "$?" -eq 1
    printf '%s\n' "$targets" | while IFS= read -r target; do
        case "$target" in
            '') continue ;;
            /*|../*|*/../*|*/..|..|.|./*|*/./*) exit 1 ;;
            */) [ -d "$target" ] && [ ! -L "${target%/}" ] || continue ;;
            *) [ -f "$target" ] && [ ! -L "$target" ] || continue ;;
        esac
        git --literal-pathspecs clean -fdX -- "$target"
    done
    if [ -d .tmp ] && [ ! -L .tmp ] && git check-ignore -q -- .tmp/; then
        find .tmp -xdev -mindepth 1 -maxdepth 1 -type f -mtime +0 -ctime +0 \
            -exec git --literal-pathspecs clean -fX -- {} +
    fi
