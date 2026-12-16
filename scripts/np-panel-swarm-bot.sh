#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# The bot program of np-panel's Bots page (testclient_bin, and through
# np-panel-hunt-bot.sh and np-panel-gather-bot.sh the bin of [bots.hunt] and [bots.gather], in
# config/np-panel.toml).
#
# The panel runs its batches with blighted-admin's batch runner, which starts
# `client-bot --config <file> fleet --bots <n>` with NW_BOT_FLEET__* variables. client-bot
# replays retail captures that this server does not have, so the panel's batches run
# old-client-bot instead: this script turns `fleet` into the old bot's command (`swarm`, or
# the `hunt` or `gather` given with `--mode`) and each NW_BOT_FLEET__ variable into that
# command's section (NW_BOT_SWARM__, NW_BOT_HUNT__, NW_BOT_GATHER__), then becomes
# old-client-bot (exec), so the runner's stop (standard input closed) and kill reach the bot.
set -euo pipefail

mode=swarm
if [[ "${1:-}" == --mode ]]; then
    mode="$2"
    shift 2
fi
case "$mode" in
    swarm | hunt | gather) ;;
    *)
        echo "np-panel-swarm-bot.sh: unknown mode $mode" >&2
        exit 2
        ;;
esac
section="NW_BOT_${mode^^}__"

bot="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/target/release/old-client-bot"

args=()
for arg in "$@"; do
    if [[ "$arg" == fleet ]]; then
        arg="$mode"
    fi
    args+=("$arg")
done

while IFS='=' read -r name value; do
    export "${section}${name#NW_BOT_FLEET__}=$value"
    unset "$name"
done < <(env | grep '^NW_BOT_FLEET__' || true)

exec "$bot" "${args[@]}"
