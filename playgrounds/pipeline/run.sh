#!/usr/bin/env bash
# Tests the whole Flare pipeline: builds a release binary of the job, uploads its
# debug files to Flare, and runs a stripped copy of the binary. Settings come from
# `.env` next to this script.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
# A target folder of its own, because this build uses other profile settings.
target="$root/target/pipeline"
build="$target/release/pipeline-playground"
# This folder is like a server: it holds only the stripped binary. The Flare
# client finds debug files next to the binary and resolves the frames itself, so
# the debug files must not be in this folder.
server="$target/server"
bin="$server/pipeline-playground"

if [[ ! -f "$here/.env" ]]; then
    echo "error: copy .env.example to .env and fill in FLARE_KEY" >&2
    exit 1
fi
set -a
# shellcheck source=/dev/null
source "$here/.env"
set +a
: "${FLARE_KEY:?set FLARE_KEY in .env}"

cd "$root"
mkdir -p "$server"
cli=(cargo run -q -p cargo-flareapp --)

echo "==> Building the release binary and its debug file"
case "$(uname -s)" in
    Darwin)
        # `packed` puts the debug info in a `.dSYM` bundle.
        CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed \
            cargo build --release -p pipeline-playground --target-dir "$target"
        debug_file="$build.dSYM"
        strip -o "$bin" "$build"
        ;;
    Linux)
        # Without a build ID, the binary and its `.debug` file get different debug IDs.
        RUSTFLAGS="-C link-arg=-Wl,--build-id" \
            cargo build --release -p pipeline-playground --target-dir "$target"
        debug_file="$build.debug"
        objcopy --only-keep-debug "$build" "$debug_file"
        objcopy --strip-debug --strip-unneeded "$build" "$bin"
        objcopy --add-gnu-debuglink="$debug_file" "$bin"
        ;;
    *)
        echo "error: run.sh supports macOS and Linux" >&2
        exit 1
        ;;
esac

echo
echo "==> The stripped binary that runs"
"${cli[@]}" check "$bin" || true

echo
echo "==> Uploading the debug file"
"${cli[@]}" upload-debug-files --endpoint "${FLARE_UPLOAD_ENDPOINT:-https://flareapp.io}" "$debug_file"

echo
echo "==> Running the job"
log="$server/run.log"
FLARE_DEBUG=true "$bin" 2>&1 | tee "$log"

# The debug lines of the client have the `flareapp` target. Colors are removed first.
if sed $'s/\x1b\\[[0-9;]*m//g' "$log" | grep -E 'flareapp: .*(failed|rejected|gave up|dropped)' > /dev/null; then
    echo
    echo "error: Flare did not accept everything, see the flareapp lines above" >&2
    exit 1
fi

echo
echo "==> Done. Check the errors, logs and traces of your project on Flare."
