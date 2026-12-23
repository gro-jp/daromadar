#!/bin/zsh
# usage: gate-when-quiet.sh <worktree> <log>: waits (up to 3 h) for a 1-minute load below 6, then runs verify --full once
cd $1 && export PATH="$HOME/.cargo/bin:$PATH" && set -a && . .config/it.env && set +a
n=0; while [ "$(sysctl -n vm.loadavg | awk '{print ($2<'${Q1:-6}' && $3<'${Q5:-9}')}')" != 1 ]; do n=$((n+1)); [ $n -gt 720 ] && { echo "gave up waiting for a quieter machine"; uptime; exit 3; }; sleep 15; done
uptime; git rev-parse --short HEAD; cargo xtask verify --full > $2 2>&1; echo "exit $?"; grep -E "OVER BUDGET|MEASURABLE|verify:|FAIL|TIMEOUT|PASS +[0-9]" $2 | cut -c1-200 | tail -40; uptime
