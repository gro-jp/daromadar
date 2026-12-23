#!/bin/zsh
# usage: budget-when-quiet.sh <worktree> [max-wait-minutes]: waits for 1-min load < 3 and 5-min < 4, then runs a FRESH
# fast tier (test-budget reads target/nextest/default/junit.xml of the last run) and test-budget; prints the load before
# and after, so a spike during the run is visible.
cd $1 && export PATH="$HOME/.cargo/bin:$PATH"
max=$(( ${2:-360} * 4 )); n=0
while [ "$(sysctl -n vm.loadavg | awk '{print ($2<3 && $3<4)}')" != 1 ]; do n=$((n+1)); [ $n -gt $max ] && { echo "gave up waiting"; uptime; exit 3; }; sleep 15; done
uptime; git rev-parse --short HEAD
cargo nextest run --workspace --lib --locked > /dev/null 2>&1; echo "nextest exit $?"; uptime
cargo xtask test-budget 2>&1 | grep -E 'OVER|total|whole run|MEASURABLE' | cut -c1-200 | tail -6; echo "budget exit ${pipestatus[1]}"; uptime
