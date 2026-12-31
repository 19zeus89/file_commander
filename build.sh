#!/bin/sh
# Builds Commander on Linux and macOS: target/release/commander, commander-tui
# and beside them the folder lang, without which the programs know only English.
#
#   ./build.sh                    build
#   ./build.sh --test             run the tests before
#   ./build.sh --out ~/commander  put the programs and the languages there, too
set -eu

usage() {
    sed -n '2,7s/^# \{0,1\}//p' "$0"
    exit "$1"
}

test=
out=
while [ $# -gt 0 ]; do
    case $1 in
        --test) test=1 ;;
        --out)
            [ $# -ge 2 ] || usage 2
            out=$2
            shift
            ;;
        -h | --help) usage 0 ;;
        *) usage 2 ;;
    esac
    shift
done
# Before the folder is changed: the path may be a relative one.
case $out in
    '' | /*) ;;
    *) out=$PWD/$out ;;
esac
cd "$(dirname "$0")"

command -v cargo > /dev/null || {
    echo 'cargo is not found, install Rust: https://rustup.rs' >&2
    exit 1
}

languages() {
    mkdir -p "$1/lang"
    cp lang/*.json "$1/lang/"
}

[ -z "$test" ] || cargo test --workspace
cargo build --release -p commander-gui -p commander-tui

release=${CARGO_TARGET_DIR:-target}/release
languages "$release"
if [ -n "$out" ]; then
    mkdir -p "$out"
    # A program that runs cannot be written over, but its name can be given away.
    for program in commander commander-tui; do
        cp "$release/$program" "$out/$program.new"
        mv -f "$out/$program.new" "$out/$program"
    done
    languages "$out"
    release=$out
fi
echo "Ready: $release"
