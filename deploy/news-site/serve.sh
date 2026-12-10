#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# serve.sh - a stand-in community website for the local test world, on http://127.0.0.1:8090.
# edge-http's [website] site_url points here. It serves:
#   api/news               the launcher news feed (GET /api/news?target=launcher)
#   api/game/cms/motd      the game's message of the day (edge-http asks once a minute)
#   media/<id>.jpg         the post pictures
# Edit api/news and restart the launcher to see the change; no server restart is needed.
# server.log (this script's log) stays out of git.
# scripts/live-stack.sh starts this folder by itself when [website] points here; use this script
# only to serve it without the stack. Start: bash deploy/news-site/serve.sh
set -euo pipefail
cd "$(dirname "$0")"
port="${NEWS_SITE_PORT:-8090}"
if ss -ltn "sport = :$port" | grep -q LISTEN; then
  echo "news site: port $port is already in use (already running?)"
  exit 0
fi
nohup python3 -m http.server "$port" --bind 127.0.0.1 >server.log 2>&1 &
echo "news site: http://127.0.0.1:$port (pid $!, log $(pwd)/server.log)"
