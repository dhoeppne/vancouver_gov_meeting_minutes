#!/usr/bin/env bash
# Parity harness: run the Python and the Rust scraper side by side on two
# copies of one snapshot of the archive, then diff what they wrote.
#
# Run on Hyperion from a checkout of this branch:
#   rust/parity/run.sh build      # build the three images
#   rust/parity/run.sh snapshot   # copy the live archive, read-only
#   rust/parity/run.sh scrape     # run both scrapers, network on
#   REWIND_DAYS=21 rust/parity/run.sh scrape   # forget the last 21 days
#                                 # first (rewind.py), so both refetch
#   rust/parity/run.sh diff       # diff the trees and council-mcp's view
#   rust/parity/run.sh extract    # Rust text of every PDF vs its .txt
#   rust/parity/run.sh all        # all of the above, in order
#
# It reads the live archive and writes only under $WORK. It never touches
# the live archive, the systemd unit or its timer.
set -euo pipefail

LIVE=${LIVE:-/mnt/hyperion_share_fast/vancouver_meeting_reports}
WORK=${WORK:-/home/david/tmp/scraper-parity}
# A directory that holds agent_mcp/ (chaperone-runners images/agent-mcp/src).
AGENT_MCP_SRC=${AGENT_MCP_SRC:-$WORK/agent-mcp-src}
RS_IMAGE=vancouver-scrape:parity
TOOLS_IMAGE=vancouver-scrape-tools:parity
PY_IMAGE=vancouver-scrape-py:parity
UIDGID=1000:1000
root=$(cd "$(dirname "$0")/../.." && pwd)
# The helper scripts are mounted, so editing them needs no image rebuild.
helpers=(-v "$root/rust/parity:/parity:ro")

build() {
    DOCKER_BUILDKIT=1 docker build -f "$root/rust/Dockerfile" -t "$RS_IMAGE" "$root"
    DOCKER_BUILDKIT=1 docker build -f "$root/rust/Dockerfile" --target tools -t "$TOOLS_IMAGE" "$root"
    DOCKER_BUILDKIT=1 docker build -f "$root/rust/parity/Dockerfile.python" -t "$PY_IMAGE" "$root"
    docker image ls --format '{{.Repository}}:{{.Tag}} {{.Size}}' | grep -E '^vancouver-scrape'
}

snapshot() {
    mkdir -p "$WORK/snap"
    # Reports and briefs belong to the agents, not the scraper.
    rsync -a --delete --exclude=/briefs/ --exclude='/_backup-*' --exclude='/*/reports/' "$LIVE/" "$WORK/snap/"
    date -u +%FT%TZ > "$WORK/snap.taken"
    du -sh "$WORK/snap"
}

scrape() {
    for side in py rs; do
        rm -rf "${WORK:?}/$side" "$WORK/logs/$side"
        cp -a "$WORK/snap" "$WORK/$side"
        mkdir -p "$WORK/logs/$side"
        if [ -n "${REWIND_DAYS:-}" ]; then
            docker run --rm -u $UIDGID -v "$WORK/$side:/data" "${helpers[@]}" --entrypoint python "$PY_IMAGE" \
                /parity/rewind.py /data "$REWIND_DAYS" "$(date -u +%F)"
        fi
    done
    local t0
    t0=$(date +%s)
    docker run --rm --name parity-py -u $UIDGID -e TZ=UTC \
        -v "$WORK/py:/data" -v "$WORK/logs/py:/logs" \
        "$PY_IMAGE" --data-dir /data --log-dir /logs >"$WORK/logs/py.out" 2>&1 &
    local py=$!
    docker run --rm --name parity-rs -u $UIDGID -e TZ=UTC \
        -v "$WORK/rs:/data" -v "$WORK/logs/rs:/logs" \
        "$RS_IMAGE" --once --data-dir /data --log-dir /logs >"$WORK/logs/rs.out" 2>&1 &
    local rs=$!
    local pyc=0 rsc=0
    wait $py || pyc=$?
    echo "python exited $pyc after $(( $(date +%s) - t0 ))s"
    wait $rs || rsc=$?
    echo "rust exited $rsc after $(( $(date +%s) - t0 ))s"
    tail -n 1 "$WORK/logs/py/scrape.log" "$WORK/logs/rs/scrape.log"
}

diff_trees() {
    local today
    today=$(date -u +%F)
    docker run --rm -u $UIDGID -v "$WORK:/work" "${helpers[@]}" --entrypoint python "$PY_IMAGE" \
        /parity/diff_trees.py /work/snap /work/py /work/rs --json /work/diff.json | tee "$WORK/diff.txt" || true
    for side in py rs; do
        docker run --rm -u $UIDGID -v "$WORK:/work" -v "$AGENT_MCP_SRC:/agent:ro" -e PYTHONPATH=/agent \
            "${helpers[@]}" --entrypoint python "$PY_IMAGE" /parity/council_parse.py "/work/$side" "$today" "/work/council-$side.json"
    done
    if cmp -s "$WORK/council-py.json" "$WORK/council-rs.json"; then
        echo "council-mcp: identical view of both trees"
    else
        echo "council-mcp: the views differ:"
        diff <(python3 -m json.tool "$WORK/council-py.json") <(python3 -m json.tool "$WORK/council-rs.json") | head -40 || true
    fi
}

extract() {
    rm -rf "$WORK/extract"
    mkdir -p "$WORK/extract"
    docker run --rm -u $UIDGID -v "$WORK:/work" "${helpers[@]}" --entrypoint python "$PY_IMAGE" \
        /parity/extract_pairs.py list /work/snap > "$WORK/pairs.txt"
    echo "$(wc -l < "$WORK/pairs.txt") PDF/.txt pairs"
    local t0
    t0=$(date +%s)
    docker run --rm -u $UIDGID -v "$WORK/snap:/snap:ro" -v "$WORK/extract:/out" -v "$WORK/pairs.txt:/pairs.txt:ro" \
        --entrypoint /usr/local/bin/pdftext "$TOOLS_IMAGE" --batch /snap /out /pairs.txt
    echo "extracted in $(( $(date +%s) - t0 ))s"
    docker run --rm -u $UIDGID -v "$WORK:/work" "${helpers[@]}" --entrypoint python "$PY_IMAGE" \
        /parity/extract_pairs.py compare /work/snap /work/extract /work/pairs.txt | tee "$WORK/extract.txt"
}

case "${1:-all}" in
    build) build ;;
    snapshot) snapshot ;;
    scrape) scrape ;;
    diff) diff_trees ;;
    extract) extract ;;
    all) build; snapshot; extract; scrape; diff_trees ;;
    *) echo "usage: $0 build|snapshot|scrape|diff|extract|all" >&2; exit 2 ;;
esac
