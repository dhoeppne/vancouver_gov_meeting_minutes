#!/usr/bin/env bash
# Build the scraper image on Hyperion (or any Docker host), tagged with the
# git commit and with :local. The host needs Docker only, no Rust.
#
#   rust/build.sh            # build vancouver-scrape:<sha> and :local
#   rust/build.sh --print    # print the tag it would build, and exit
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
sha=$(git -C "$root" rev-parse --short=12 HEAD)
if [ -n "$(git -C "$root" status --porcelain -- rust scripts/data)" ]; then
    sha="$sha-dirty"
fi
tag="vancouver-scrape:$sha"
if [ "${1:-}" = "--print" ]; then
    echo "$tag"
    exit 0
fi

DOCKER_BUILDKIT=1 docker build -f "$root/rust/Dockerfile" -t "$tag" -t vancouver-scrape:local "$root"
docker image ls vancouver-scrape --format '{{.Repository}}:{{.Tag}} {{.Size}}' | grep -F "$sha"
echo "built $tag (also tagged vancouver-scrape:local)"
