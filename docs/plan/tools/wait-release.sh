#!/bin/zsh
# usage: wait-release.sh <merge commit>
export GH_TOKEN=$(gh auth token --user gro-jp); sha=$1; n=0; id=""
while [ -z "$id" ] && [ $n -lt 30 ]; do id=$(gh run list --repo gro-jp/daromadar --workflow release.yml --limit 10 --json databaseId,headSha -q ".[]|select(.headSha==\"$sha\")|.databaseId" 2>/dev/null); n=$((n+1)); [ -z "$id" ] && sleep 10; done
n=0; while :; do s=$(gh run view $id --repo gro-jp/daromadar --json status,conclusion -q '.status+" "+(.conclusion // "")' 2>/dev/null); case "$s" in completed*) echo "release run $id: $s"; break;; esac; n=$((n+1)); [ $n -gt 90 ] && { echo "gave up: $s"; break; }; sleep 20; done
gh release list --repo gro-jp/daromadar --limit 2
