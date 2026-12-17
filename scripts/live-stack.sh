#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Starts a local test world for the live panel: edge-http (HTTPS on port 8443), world-director,
# 1 to 8 sims, rep-gateway, and then blighted-admin in the foreground. Ctrl-C stops all of them.
# Usage: live-stack.sh [sims]   (default 4 sims of up to 4,000 players each, so 16,000 fit;
# run `cargo build --release` first; NW_GAME_DIR names the game install)
# LIVE_STACK_SNAPSHOT_MS sets the sim snapshot interval (default 250; 0 turns snapshots off, to
# measure what they cost).
# LIVE_STACK_TICK_THREADS sets the threads of each sim's mob and bundle steps (default 4; 0 = every
# core of the PC for each sim).
# LIVE_STACK_TUTORIAL=0 starts no tutorial sim. By default one more sim, sim-tutorial, runs the
# tutorial level: new characters play it, and its exit puts them on a start beach with the
# beach's quest. With no tutorial sim, new characters start at the director's start_positions
# with no start quest. Bot load tests may want it off, as new bot characters go to it too.
# It needs the git-ignored local files below. The servers get the secrets of the env file;
# blighted-admin does not (its bot batches read the env file themselves). Logs go to LOG_DIR.
# LIVE_STACK_ROOT overrides the repository folder (used by the tests).
# LIVE_STACK_EDGE_PING_PORT sets the edge's region ping port (default 8080, plus the instance shift).
# LIVE_STACK_EDGE_PING_ADDRESS sets the address the region ping listens on (default 127.0.0.1;
# 0.0.0.0 on a server that players reach, with the port open in the firewall).
# LIVE_STACK_LOGIN_FAIL_LIMIT sets the edge's login attempt limit per address and user name
# (default 50000, for bot load tests from this computer; 10 on a server that players reach, the
# limit of config/edge.toml). Bot swarms that log in many bots at once need the high default.
# LIVE_STACK_ADMIN_PORT sets the admin site's port (default 9180, plus the instance shift).
# One loop runs the servers (edge, director, social, sim-1 to sim-N, gateway) and reads the
# control FIFO (LOG_DIR/control), one command per line:
#   stop             stops every server; blighted-admin and the loop keep running
#   start            starts every server (after a stop), or the ones that are not running
#   restart          stop, then start
#   restart <name>   stops one server and starts it again (edge, director, social, sim-N, gateway)
#   restart-world    stops the world-director, the social service and the sims and starts them
#                    again; the other programs keep running (the Studio page's Apply uses it)
# Results go to LOG_DIR/control.log. After each command the loop writes LOG_DIR/state.json:
#   {"running": true, "busy": null, "programs": {"edge": 123, "sim-1": null, ...}, "changed_ms": 1}
# running is false after a stop; busy names the command while it runs; a program that is not
# running has the pid null. The admin site's Server page reads it (docs/admin-site.md). A
# restarted server adds to its log after a line `=== <command> <time> ===`.
# LIVE_STACK_INSTANCE=2 (up to 9) starts a second test world next to the first: every port moves
# up by 100 per instance, the world id ends in the instance number, the logs go to
# local-data/logs/live-<instance>/, and the bots get their own names (edge config and remote
# config copied there).
# A stand-in community website: when the edge config's [website] site_url is http:// on this
# computer (http://127.0.0.1:<port> or http://localhost:<port>) and deploy/news-site/ exists,
# the stack serves that folder there with python3 (api/news is the launcher feed,
# api/game/cms/motd the message of the day, media/ the pictures; docs/website-integration.md) and
# stops it with the rest. A port that already listens is left alone.
set -euo pipefail

readonly EXIT_USAGE=2
readonly EXIT_MISSING=3
readonly INSTANCE="${LIVE_STACK_INSTANCE:-1}"
if [[ ! "$INSTANCE" =~ ^[1-9]$ ]]; then
  echo "live stack: LIVE_STACK_INSTANCE must be 1 to 9, not '$INSTANCE'" >&2
  exit "$EXIT_USAGE"
fi
readonly PORTS_PER_INSTANCE=100
readonly SHIFT=$(((INSTANCE - 1) * PORTS_PER_INSTANCE))
readonly FIRST_WORLD_ID="8d0f4c2e-0000-4000-8000-000000000001"
WORLD_ID="$(printf '8d0f4c2e-0000-4000-8000-%012d' "$INSTANCE")"
readonly WORLD_ID
# The director splits the map into strips of equal width, west to east. With 5 or more sims the
# westmost strip (x below 2,048 m) is sea with no start point, so that sim stays empty.
readonly DEFAULT_SIMS=4
readonly ROOT="${LIVE_STACK_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
readonly BIN="target/release"
readonly ENV_FILE="local-data/m3-test.env"
readonly EDGE_CONFIG="local-data/edge-http/edge.toml"
readonly DIRECTOR_CONFIG="local-data/world-director.toml"
readonly SOCIAL_CONFIG="config/social.toml"
readonly NEWS_SITE_DIR="deploy/news-site"
# The remote config folder of an edge config that names none.
readonly DEFAULT_REMOTE_CONFIG_DIR="config/remote-config"
if ((INSTANCE == 1)); then
  readonly LOG_DIR="local-data/logs/live"
else
  readonly LOG_DIR="local-data/logs/live-$INSTANCE"
fi
readonly CONTROL_FIFO="$LOG_DIR/control"
readonly CONTROL_LOG="$LOG_DIR/control.log"
readonly STATE_FILE="$LOG_DIR/state.json"
readonly RESTART_WORLD="restart-world"
# How often the script looks for the first state file before it starts blighted-admin.
readonly STATE_POLL_S=0.2
readonly EDGE_PORT=$((8443 + SHIFT))
readonly EDGE_LISTEN="0.0.0.0:$EDGE_PORT"
readonly EDGE_METRICS_LISTEN="127.0.0.1:$((9100 + SHIFT))"
# The bots send no region ping; a high port needs no right to bind. LIVE_STACK_EDGE_PING_PORT
# moves it when another program holds 8080 (2026-11-23: a Steam helper listens on 127.0.0.1:8080).
readonly DEFAULT_EDGE_PING_PORT=8080
readonly EDGE_PING_PORT=$((${LIVE_STACK_EDGE_PING_PORT:-$DEFAULT_EDGE_PING_PORT} + SHIFT))
# LIVE_STACK_EDGE_PING_ADDRESS=0.0.0.0 lets players reach the region ping (a public server).
readonly EDGE_PING_LISTEN="${LIVE_STACK_EDGE_PING_ADDRESS:-127.0.0.1}:$EDGE_PING_PORT"
readonly GATEWAY_PORT=$((33435 + SHIFT))
# LIVE_STACK_ADMIN_PORT moves the admin site when another program holds 9180 (2026-12-07: a
# Logitech G HUB updater listens on 127.0.0.1:9180; WSL with mirrored networking shares it).
readonly DEFAULT_ADMIN_PORT=9180
readonly ADMIN_LISTEN="127.0.0.1:$((${LIVE_STACK_ADMIN_PORT:-$DEFAULT_ADMIN_PORT} + SHIFT))"
readonly PANEL_URL="http://$ADMIN_LISTEN/live"
# The sim metrics ports that local-data/client-bot.toml reads (port 9103 is the director's).
readonly SIM_METRICS_PORTS=(
  $((9102 + SHIFT)) $((9104 + SHIFT)) $((9105 + SHIFT)) $((9106 + SHIFT))
  $((9107 + SHIFT)) $((9108 + SHIFT)) $((9109 + SHIFT)) $((9110 + SHIFT))
)
# The tutorial sim's metrics port, after the social service's.
readonly TUTORIAL_METRICS_PORT=$((9112 + SHIFT))
readonly TUTORIAL_SIM="sim-tutorial"
# The tutorial level (nw_sim_core::TUTORIAL_FOLDER); `just collision` builds its collision.
readonly TUTORIAL_LEVEL="ftue_v2"
readonly GATEWAY_METRICS_LISTEN="127.0.0.1:$((9101 + SHIFT))"
readonly DIRECTOR_METRICS_LISTEN="127.0.0.1:$((9103 + SHIFT))"
readonly SOCIAL_METRICS_LISTEN="127.0.0.1:$((9111 + SHIFT))"
readonly GATEWAY_METRICS_URL="http://$GATEWAY_METRICS_LISTEN/metrics"
readonly DIRECTOR_METRICS_URL="http://$DIRECTOR_METRICS_LISTEN/metrics"
# Bot names of a second world (letters only), so they never share an account with the first.
readonly INSTANCE_BOT_PREFIX="Instbot"
readonly DEFAULT_SNAPSHOT_INTERVAL_MS=250
readonly DEFAULT_SIM_TICK_THREADS=4
# Bots do not spread evenly over the sims' cells: each sim takes twice its usual 2,000.
readonly SIM_MAX_PLAYERS=4000
# Bots log in fast and all from this PC: room for 10,000 of them (the M5 load test settings).
readonly LOGIN_FAIL_LIMIT="${LIVE_STACK_LOGIN_FAIL_LIMIT:-50000}"
# More than one gateway worker needs SO_REUSEPORT, which is Unix-only; on Windows the gateway
# can only run a single worker.
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) readonly GATEWAY_WORKERS=1 ;;
  *) readonly GATEWAY_WORKERS=12 ;;
esac
readonly GATEWAY_MAX_CONNECTIONS=12000
readonly HANDSHAKES_PER_IP_PER_SECOND=1000
# The sim joins after the director runs; the gateway starts after the sim has its cells.
readonly DIRECTOR_START_S=2
readonly SIM_START_S=8
readonly PROGRAMS=(edge-http world-director social sim rep-gateway blighted-admin client-bot)

sims="${1:-$DEFAULT_SIMS}"
if [[ ! "$sims" =~ ^[1-9][0-9]*$ ]] || ((sims > ${#SIM_METRICS_PORTS[@]})); then
  echo "live stack: sims must be 1 to ${#SIM_METRICS_PORTS[@]}, not '$sims'" >&2
  exit "$EXIT_USAGE"
fi

snapshot_interval_ms="${LIVE_STACK_SNAPSHOT_MS:-$DEFAULT_SNAPSHOT_INTERVAL_MS}"
if [[ ! "$snapshot_interval_ms" =~ ^[0-9]+$ ]]; then
  echo "live stack: LIVE_STACK_SNAPSHOT_MS must be a whole number of ms, not '$snapshot_interval_ms'" >&2
  exit "$EXIT_USAGE"
fi

sim_tick_threads="${LIVE_STACK_TICK_THREADS:-$DEFAULT_SIM_TICK_THREADS}"
if [[ ! "$sim_tick_threads" =~ ^[0-9]+$ ]]; then
  echo "live stack: LIVE_STACK_TICK_THREADS must be a whole number of threads, not '$sim_tick_threads'" >&2
  exit "$EXIT_USAGE"
fi

tutorial="${LIVE_STACK_TUTORIAL:-1}"
if [[ ! "$tutorial" =~ ^[01]$ ]]; then
  echo "live stack: LIVE_STACK_TUTORIAL must be 0 or 1, not '$tutorial'" >&2
  exit "$EXIT_USAGE"
fi

cd "$ROOT"

missing=()
for file in "$ENV_FILE" "$EDGE_CONFIG" "$DIRECTOR_CONFIG"; do
  [[ -f "$file" ]] || missing+=("$file")
done
for program in "${PROGRAMS[@]}"; do
  [[ -x "$BIN/$program" ]] || missing+=("$BIN/$program")
done
[[ -n "${NW_GAME_DIR:-}" ]] || missing+=("NW_GAME_DIR")
if ((${#missing[@]} > 0)); then
  echo "live stack: missing ${missing[*]}" >&2
  echo "Run 'cargo build --release', set NW_GAME_DIR, and keep the local-data files." >&2
  exit "$EXIT_MISSING"
fi
# The domain is only in the git-ignored edge config, never in this repository.
DOMAIN="$(sed -n 's/^domain *= *"\(.*\)" *$/\1/p' "$EDGE_CONFIG")"
if [[ -z "$DOMAIN" ]]; then
  echo "live stack: $EDGE_CONFIG names no domain (domain = \"<your domain>\")" >&2
  exit "$EXIT_MISSING"
fi
readonly DOMAIN
readonly LOGIN_URL="https://login.$DOMAIN:$EDGE_PORT"
readonly GAME_URL="https://game.$DOMAIN:$EDGE_PORT"

mkdir -p "$LOG_DIR"
# The programs of the main shell: the news site, the world loop and blighted-admin.
pids=()
stop_all() {
  kill "${pids[@]}" 2>/dev/null || true
  wait "${pids[@]}" 2>/dev/null || true
  rm -f "$CONTROL_FIFO" "$STATE_FILE"
}
trap stop_all EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# The servers in start order, and the ones restart-world restarts.
world_programs=(director social)
if ((tutorial)); then
  world_programs+=("$TUTORIAL_SIM")
fi
for ((index = 0; index < sims; index++)); do
  world_programs+=("sim-$((index + 1))")
done
readonly world_programs
readonly all_programs=(edge "${world_programs[@]}" gateway)

# The pid of each running server by name (in the world loop's shell).
declare -A program_pids=()
# Empty at the first start: each server starts a new log. After that, the command that starts a
# server again: it goes into the log as a line, and the server adds to the log, so the log of the
# run before stays.
log_marker=""
# false after a stop: the stack is meant to be down.
running=true

# Starts one server with the secrets of the env file; its output goes to LOG_DIR/<name>.log.
start_server() {
  local name="$1"
  shift
  local log="$LOG_DIR/$name.log"
  if [[ -n "$log_marker" ]]; then
    echo "=== $log_marker $(date -Is) ===" >>"$log"
  else
    : >"$log"
  fi
  (
    set -a
    # shellcheck source=/dev/null
    . "$ENV_FILE"
    set +a
    exec "$@"
  ) >>"$log" 2>&1 &
  program_pids["$name"]=$!
}

start_edge() {
  start_server edge env NW_EDGE_HTTPS_LISTEN="$EDGE_LISTEN" \
    NW_EDGE_PING_LISTEN="$EDGE_PING_LISTEN" NW_EDGE_METRICS_LISTEN="$EDGE_METRICS_LISTEN" \
    NW_EDGE_PUBLIC_HTTPS_PORT="$EDGE_PORT" NW_EDGE_PUBLIC_PING_PORT="$EDGE_PING_PORT" \
    NW_EDGE_AUTH__LOGIN_FAIL_LIMIT="$LOGIN_FAIL_LIMIT" \
    "$BIN/edge-http" --config "$edge_config" serve
}

start_director() {
  start_server director env NW_DIRECTOR_WORLD_ID="$WORLD_ID" \
    NW_DIRECTOR_METRICS_LISTEN="$DIRECTOR_METRICS_LISTEN" \
    "$BIN/world-director" --config "$DIRECTOR_CONFIG"
}

start_social() {
  start_server social env NW_SOCIAL_WORLD_ID="$WORLD_ID" NW_SOCIAL_GAME_DIR="$NW_GAME_DIR" \
    NW_SOCIAL_METRICS_LISTEN="$SOCIAL_METRICS_LISTEN" \
    "$BIN/social" --config "$SOCIAL_CONFIG"
}

# Starts sim number $1 (from 0). Each sim reads its world from the edge config this stack's edge
# runs with (a second world has its own copy), not from the committed example.
start_sim() {
  local index="$1"
  local sim_id="sim-$((index + 1))"
  start_server "$sim_id" env NW_SIM_SIM_ID="$sim_id" NW_SIM_MOB_ID_BLOCK="$((index + 1))" \
    NW_SIM_WORLD_ID="$WORLD_ID" \
    NW_SIM_EDGE_CONFIG="$edge_config" \
    NW_SIM_METRICS_LISTEN="127.0.0.1:${SIM_METRICS_PORTS[index]}" \
    NW_SIM_TICK_THREADS="$sim_tick_threads" NW_SIM_MAX_PLAYERS="$SIM_MAX_PLAYERS" \
    NW_SIM_ADMIN__SNAPSHOT_INTERVAL_MS="$snapshot_interval_ms" "$BIN/sim"
}

# Starts the tutorial sim. It owns no open-world cells; the director sends new characters to it,
# and its exit hands them to the open sim that owns their start beach.
start_tutorial_sim() {
  start_server "$TUTORIAL_SIM" env NW_SIM_SIM_ID="$TUTORIAL_SIM" NW_SIM_WORLD_ID="$WORLD_ID" \
    NW_SIM_LEVEL="$TUTORIAL_LEVEL" NW_SIM_EDGE_CONFIG="$edge_config" \
    NW_SIM_METRICS_LISTEN="127.0.0.1:$TUTORIAL_METRICS_PORT" \
    NW_SIM_TICK_THREADS="$sim_tick_threads" NW_SIM_MAX_PLAYERS="$SIM_MAX_PLAYERS" \
    NW_SIM_ADMIN__SNAPSHOT_INTERVAL_MS="$snapshot_interval_ms" "$BIN/sim"
}

start_gateway() {
  start_server gateway env NW_GATEWAY_WORKERS="$GATEWAY_WORKERS" \
    NW_GATEWAY_WORLD_ID="$WORLD_ID" NW_GATEWAY_UDP_LISTEN="0.0.0.0:$GATEWAY_PORT" \
    NW_GATEWAY_METRICS_LISTEN="$GATEWAY_METRICS_LISTEN" \
    NW_GATEWAY_LIMITS__MAX_CONNECTIONS="$GATEWAY_MAX_CONNECTIONS" \
    NW_GATEWAY_LIMITS__HANDSHAKES_PER_IP_PER_SECOND="$HANDSHAKES_PER_IP_PER_SECOND" \
    "$BIN/rep-gateway" serve
}

# Starts the server named $1 (a name of all_programs).
start_program() {
  case "$1" in
    edge) start_edge ;;
    director) start_director ;;
    social) start_social ;;
    gateway) start_gateway ;;
    "$TUTORIAL_SIM") start_tutorial_sim ;;
    sim-*) start_sim "$((${1#sim-} - 1))" ;;
  esac
}

# Whether $1 is a server of this stack.
known_program() {
  local name
  for name in "${all_programs[@]}"; do
    if [[ "$name" == "$1" ]]; then
      return 0
    fi
  done
  return 1
}

# Whether the server named $1 runs.
program_runs() {
  local pid="${program_pids[$1]:-}"
  [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null
}

# Stops the servers named in the arguments and waits for them.
stop_programs() {
  local name stopping=()
  for name in "$@"; do
    if [[ -n "${program_pids[$name]:-}" ]]; then
      stopping+=("${program_pids[$name]}")
    fi
    unset "program_pids[$name]"
  done
  if ((${#stopping[@]} > 0)); then
    kill "${stopping[@]}" 2>/dev/null || true
    wait "${stopping[@]}" 2>/dev/null || true
  fi
}

# Starts the world-director, the social service and the sims.
start_world() {
  start_director
  start_social
  sleep "$DIRECTOR_START_S"
  if ((tutorial)); then
    start_tutorial_sim
  fi
  local index
  for ((index = 0; index < sims; index++)); do
    start_sim "$index"
  done
}

# Starts every server: the sims join after the director runs; the gateway starts after the sims
# have their cells.
start_all() {
  start_edge
  start_world
  sleep "$SIM_START_S"
  start_gateway
}

# Starts the servers that do not run: all of them in order when none runs, else each missing one.
start_missing() {
  local name
  for name in "${all_programs[@]}"; do
    if program_runs "$name"; then
      for name in "${all_programs[@]}"; do
        if ! program_runs "$name"; then
          start_program "$name"
        fi
      done
      return 0
    fi
  done
  start_all
}

# Writes the state file (see the top of this script); $1 is the command that runs, or empty.
write_state() {
  local busy="null" entries=() name
  if [[ -n "$1" ]]; then
    busy="\"$1\""
  fi
  for name in "${all_programs[@]}"; do
    if program_runs "$name"; then
      entries+=("\"$name\": ${program_pids[$name]}")
    else
      entries+=("\"$name\": null")
    fi
  done
  local joined
  joined="$(printf ', %s' "${entries[@]}")"
  printf '{"running": %s, "busy": %s, "programs": {%s}, "changed_ms": %s}\n' \
    "$running" "$busy" "${joined#, }" "$(date +%s%3N)" >"$STATE_FILE.new"
  mv "$STATE_FILE.new" "$STATE_FILE"
}

# Runs one control line ($1); the result goes to the control log.
run_command() {
  local line="$1" command argument extra
  read -r command argument extra <<<"$line" || true
  if [[ -n "$extra" ]]; then
    command="unknown"
  fi
  case "$command" in
    "$RESTART_WORLD" | stop | start | restart)
      if [[ -n "$argument" ]] && [[ "$command" != restart ]]; then
        echo "$(date -Is) unknown: $line" >>"$CONTROL_LOG"
        return 0
      fi
      if [[ -n "$argument" ]] && ! known_program "$argument"; then
        echo "$(date -Is) unknown program: $line" >>"$CONTROL_LOG"
        return 0
      fi
      ;;
    *)
      echo "$(date -Is) unknown: $line" >>"$CONTROL_LOG"
      return 0
      ;;
  esac
  write_state "$line"
  log_marker="$line"
  case "$command" in
    "$RESTART_WORLD")
      stop_programs "${world_programs[@]}"
      start_world
      ;;
    stop)
      stop_programs "${all_programs[@]}"
      running=false
      ;;
    start)
      start_missing
      running=true
      ;;
    restart)
      if [[ -n "$argument" ]]; then
        stop_programs "$argument"
        start_program "$argument"
      else
        stop_programs "${all_programs[@]}"
        start_all
        running=true
      fi
      ;;
  esac
  write_state ""
  echo "$(date -Is) $line done" >>"$CONTROL_LOG"
}

# Runs in the background: owns every server and reads the control FIFO. The FIFO is opened
# read-write so the open never blocks and a stop signal ends the read at once.
world_loop() {
  trap 'stop_programs "${all_programs[@]}"; exit 0' TERM
  start_all
  write_state ""
  exec 3<>"$CONTROL_FIFO"
  local line
  while read -r line <&3; do
    run_command "$line"
  done
}

# A second world gets a copy of the edge config with its world id and gateway port.
edge_config="$EDGE_CONFIG"
if ((INSTANCE > 1)); then
  edge_config="$LOG_DIR/edge.toml"
  sed -e "s/$FIRST_WORLD_ID/$WORLD_ID/" \
    -e "s/127\.0\.0\.1:33435/127.0.0.1:$GATEWAY_PORT/" "$EDGE_CONFIG" >"$edge_config"
  # The remote config has one file pair per world id: the second world gets a copy of the
  # folder with the first world's pair under its own id. The edge and the sims read the folder
  # from the edge config, so the override goes to both.
  remote_config_source="$(sed -n '/^\[remote_config\]/,/^\[/s/^directory *= *"\(.*\)" *$/\1/p' "$EDGE_CONFIG")"
  remote_config_source="${remote_config_source:-$DEFAULT_REMOTE_CONFIG_DIR}"
  remote_config_copy="$LOG_DIR/remote-config"
  mkdir -p "$remote_config_copy"
  cp "$remote_config_source"/*.json "$remote_config_copy/"
  for world_file in "$remote_config_copy"/*"$FIRST_WORLD_ID".json; do
    mv "$world_file" "${world_file/$FIRST_WORLD_ID/$WORLD_ID}"
  done
  export NW_EDGE_REMOTE_CONFIG__DIRECTORY="$remote_config_copy"
fi
# The stand-in website goes first, so edge-http's first message-of-the-day pull finds it.
site_url="$(sed -n '/^\[website\]/,/^\[/s/^site_url *= *"\([^"]*\)".*$/\1/p' "$EDGE_CONFIG")"
if [[ "$site_url" =~ ^http://(127\.0\.0\.1|localhost):([0-9]+)$ ]] && [[ -d "$NEWS_SITE_DIR" ]]; then
  news_port="${BASH_REMATCH[2]}"
  # ss lists the listeners; a connect test would hang under WSL, where a closed port does not
  # refuse. Without ss, python3 itself reports a taken port in its log.
  if command -v ss >/dev/null && [[ -n "$(ss -Hltn "sport = :$news_port")" ]]; then
    echo "live stack: port $news_port already listens; the news site is not started"
  elif ! command -v python3 >/dev/null; then
    echo "live stack: no python3; the news site at $site_url is not started" >&2
  else
    start_server news-site python3 -m http.server "$news_port" --bind 127.0.0.1 \
      --directory "$NEWS_SITE_DIR"
    # The main shell stops the news site; the world loop does not own it.
    pids+=("${program_pids[news-site]}")
    unset "program_pids[news-site]"
  fi
fi
rm -f "$CONTROL_FIFO" "$STATE_FILE"
mkfifo "$CONTROL_FIFO"
world_loop &
loop_pid=$!
pids+=("$loop_pid")
metrics_urls="\"$GATEWAY_METRICS_URL\", \"$DIRECTOR_METRICS_URL\""
for ((index = 0; index < sims; index++)); do
  metrics_urls+=", \"http://127.0.0.1:${SIM_METRICS_PORTS[index]}/metrics\""
done
if ((tutorial)); then
  metrics_urls+=", \"http://127.0.0.1:$TUTORIAL_METRICS_PORT/metrics\""
fi
# blighted-admin starts once the loop started every server (its first state file).
while [[ ! -s "$STATE_FILE" ]]; do
  if ! kill -0 "$loop_pid" 2>/dev/null; then
    echo "live stack: the server loop stopped before every server started" >&2
    exit 1
  fi
  sleep "$STATE_POLL_S"
done

tutorial_note=""
if ((tutorial)); then
  tutorial_note=" (and $TUTORIAL_SIM)"
fi
echo "$sims sims run$tutorial_note; logs in $LOG_DIR. Open $PANEL_URL. Ctrl-C stops everything."
# blighted-admin runs in the background and the script waits for it, so a stop signal reaches
# the traps at once.
admin_env=(
  NW_BOT_LOGIN_URL="$LOGIN_URL" NW_BOT_GAME_URL="$GAME_URL"
  BLIGHTED_ADMIN_LISTEN="$ADMIN_LISTEN" BLIGHTED_ADMIN_LIVE__WORLD_ID="$WORLD_ID"
  BLIGHTED_ADMIN_LIVE__METRICS_URLS="[$metrics_urls]"
  BLIGHTED_ADMIN_STUDIO__CONTROL_FIFO="$CONTROL_FIFO" BLIGHTED_ADMIN_LOGS__DIR="$LOG_DIR"
)
if ((INSTANCE > 1)); then
  admin_env+=(
    BLIGHTED_ADMIN_LIVE__BOT_ACCOUNT_PREFIX="${INSTANCE_BOT_PREFIX,,}"
    BLIGHTED_ADMIN_LIVE__BOT_CHARACTER_PREFIX="$INSTANCE_BOT_PREFIX"
  )
fi
env "${admin_env[@]}" "$BIN/blighted-admin" serve &
pids+=("$!")
wait "$!"
