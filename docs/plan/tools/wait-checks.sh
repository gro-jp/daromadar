#!/bin/zsh
# usage: wait-checks.sh <pr>: waits until the six checks ended; prints the states
export GH_TOKEN=$(gh auth token --user gro-jp); n=0
while [ $n -lt 120 ]; do o=$(gh pr checks $1 --repo gro-jp/daromadar --json name,state -q '.[]|.state+" "+.name' 2>/dev/null); c=$(print -r -- "$o" | grep -c .); p=$(print -r -- "$o" | grep -cE '^(PENDING|QUEUED|IN_PROGRESS)'); [ "$c" -ge 6 ] && [ "$p" = 0 ] && break; n=$((n+1)); sleep 30; done
print -r -- "$o"
