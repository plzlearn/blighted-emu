#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# np-panel's gather bots ([bots.gather] bin): old-client-bot gather, through np-panel-swarm-bot.sh.
exec "$(dirname "${BASH_SOURCE[0]}")/np-panel-swarm-bot.sh" --mode gather "$@"
