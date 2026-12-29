#!/usr/bin/env bash
# Links the hooks into the repository's hooks directory, which all worktrees
# share. The links point to the main checkout's copies of the scripts.
set -euo pipefail

hooks="$(git rev-parse --path-format=absolute --git-common-dir)/hooks"
mkdir -p "$hooks"
for hook in pre-commit pre-push; do
	if [[ -e $hooks/$hook && ! -L $hooks/$hook ]]; then
		echo "$hooks/$hook exists and is not a link; move it away first" >&2
		exit 1
	fi
	ln -sf "../../.githooks/$hook" "$hooks/$hook"
	echo "installed $hooks/$hook"
done
