#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# The bot program of np-panel's Bots page (testclient_bin in config/np-panel.toml).
#
# The panel runs its batches with blighted-admin's batch runner, which starts
# `client-bot --config <file> fleet --bots <n>` with NW_BOT_FLEET__* variables. client-bot
# replays retail captures that this server does not have, so the panel's batches run
# old-client-bot's swarm instead: this script turns `fleet` into `swarm` and each
# NW_BOT_FLEET__ variable into NW_BOT_SWARM__, then becomes old-client-bot (exec), so the
# runner's stop (standard input closed) and kill reach the bot itself.
set -euo pipefail

bot="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/target/release/old-client-bot"

args=()
for arg in "$@"; do
    if [[ "$arg" == fleet ]]; then
        arg=swarm
    fi
    args+=("$arg")
done

while IFS='=' read -r name value; do
    export "NW_BOT_SWARM__${name#NW_BOT_FLEET__}=$value"
    unset "$name"
done < <(env | grep '^NW_BOT_FLEET__' || true)

exec "$bot" "${args[@]}"
