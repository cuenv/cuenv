#!/usr/bin/env bash
set -euo pipefail
# Pull request runs check out refs/pull/<number>/merge.
pr="${REF%%/*}"
if ! [[ "$pr" =~ ^[0-9]+$ ]]; then
	echo "docs.preview runs on pull requests only (ref: $REF)" >&2
	exit 1
fi

bun install --frozen-lockfile
cd docs
output="$(bunx --no-install wrangler preview --name "pr-$pr" --message "PR #$pr" --json)"
printf '%s\n' "$output"
# Wrangler prints upload progress to stdout before the JSON.
json="$(sed -n '/^{/,$p' <<<"$output")"
if ! url="$(jq -er '.preview.urls[0] // empty' <<<"$json")"; then
	echo "Preview pr-$pr has no URL. Enable Preview URLs on the Worker" >&2
	echo "(preview_urls in wrangler.jsonc takes effect on wrangler deploy)." >&2
	exit 1
fi

echo "Docs preview: $url"
