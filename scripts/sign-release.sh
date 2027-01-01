#!/bin/bash
# The whole way of a release from this Mac: sign-release.sh <version>
# In a clean checkout of the public commit that is to be released: pushes it, has GitHub build it, checks that the files
# come from this commit, signs the macOS app and the updates, publishes. The release itself makes the tag.
# Stopped, it goes on when started again; GitHub keeps the build for 14 days. Before: scripts/release-keys.sh, `gh auth login`.
set -euo pipefail
[ $# -eq 1 ] && [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { sed -n '2,5p' "$0"; exit 2; }
version="$1" tag="v$1"
cd "$(dirname "$0")/.."
unset BRANDING
[ ! -f client/branding.env ] || { echo "client/branding.env is here: a release is the neutral build" >&2; exit 2; }
. client/scripts/brand.sh
stop() { echo "$1" >&2; exit 1; }
command -v gh >/dev/null || stop "gh is missing: brew install gh"
[ -z "$(git status --porcelain)" ] || stop "uncommitted or untracked files"
[ "$brand_version" = "$version" ] || stop "client/Cargo.toml has version $brand_version"
[[ "$BRAND_UPDATES" =~ ^https://github\.com/([^/]+/[^/]+)/releases/latest/download$ ]] ||
    stop "client/brand/neutral.env has no feed on GitHub: scripts/release-keys.sh"
repository="${BASH_REMATCH[1]}"
[[ "$(git config --get remote.origin.url)" =~ github\.com[:/]"$repository"(\.git)?$ ]] || stop "origin is not $repository"
scripts/release-keys.sh check
# Put there by whoever prepared this commit, and never in it.
BRAND_PRIVATE="$(git rev-parse --path-format=absolute --git-path private-words)"
[ -f "$BRAND_PRIVATE" ] || { echo "note: no $BRAND_PRIVATE, private names are not looked for" >&2; BRAND_PRIVATE=; }
BRAND_MAC_IDENTITY="$BRAND_NAME Release"
brand_mac_identity
[ "$(gh api "repos/$repository/immutable-releases" --jq .enabled 2>/dev/null)" = true ] ||
    stop "https://github.com/$repository/settings: switch on Releases → Enable release immutability (or: gh auth login)"

commit="$(git rev-parse HEAD)" branch="$(git symbolic-ref --short HEAD)"
draft="$(gh release view "$tag" --repo "$repository" --json isDraft --jq .isDraft 2>/dev/null || true)"
[ "$draft" != false ] || stop "$tag is published already"
[ -z "$draft" ] || stop "a draft is left from a stopped run: gh release delete $tag --repo $repository, then this again"
no_tag() {
    local there
    there="$(git ls-remote origin "refs/tags/$tag")"
    [ -z "$there" ] || stop "$tag is on GitHub already, only the release may make it"
}
no_tag
git push -q --no-follow-tags origin "HEAD:refs/heads/$branch"

run() {
    gh run list --repo "$repository" --workflow release.yml --event workflow_dispatch --commit "$commit" --limit 1 \
        --json databaseId --jq '.[].databaseId'
}
id="$(run)"
if [ -z "$id" ]; then
    gh workflow run release.yml --repo "$repository" --ref "$branch" -f "version=$version"
    for _ in {1..40}; do
        id="$(run)"
        [ -z "$id" ] || break
        sleep 3
    done
    [ -n "$id" ] || stop "GitHub does not show the build of $commit yet: start this again"
fi
echo "waiting for https://github.com/$repository/actions/runs/$id, up to an hour"
gh run watch "$id" --repo "$repository" --exit-status --interval 20 >/dev/null ||
    stop "no finished build. If it failed: gh run rerun $id --repo $repository, then this again"

work="$(mktemp -d)"
trap 'rm -rf "${work:?}"' EXIT
built="$work/built" feed="$work/feed"
mkdir "$built" "$feed" "$work/app"
gh run download "$id" --repo "$repository" --name release --dir "$built" ||
    stop "no files of this build. If they have expired: gh run rerun $id --repo $repository, then this again"
mac="$(brand_feed_file macos)" win="$(brand_feed_file windows)" setup="$(brand_feed_file setup)"
debs=("$(brand_feed_file linux)" "$(brand_feed_file linux-arm64)")
servers=("server-$version-linux-amd64.tar.gz" "server-$version-linux-arm64.tar.gz" "server-$version-image.txt")
for file in notes.md "unsigned-$mac" "$win" "$setup" "${debs[@]}" "${servers[@]}"; do
    gh attestation verify "$built/$file" --repo "$repository" --signer-workflow "$repository/.github/workflows/release.yml" \
        --source-ref "refs/heads/$branch" --source-digest "$commit" --deny-self-hosted-runners >/dev/null ||
        stop "no proof that GitHub built $file from $commit"
done

ditto -x -k "$built/unsigned-$mac" "$work/app"
app="$(ls -d "$work"/app/*/*.app)"
codesign --verify --strict "$app"
(cd client && brand_mac_sign "$app")
# The installer holds that program and these texts, compressed: random bytes make short words.
brand_private "$work/app" "$built/$win" "$built/notes.md"
brand_packed "${debs[@]/#/$built/}"
brand_mac_zip "$(dirname "$app")" "$work/$mac"
brand_feed macos "$work/$mac" "$feed"
brand_feed windows "$built/$win" "$feed"
brand_feed setup "$built/$setup" "$feed"
brand_feed linux "$built/${debs[0]}" "$feed"
brand_feed linux-arm64 "$built/${debs[1]}" "$feed"
scripts/release-keys.sh sign "$feed"
rm "${feed:?}"/*.build
(cd "$built" && cp "${servers[@]}" "$feed/")
(cd "$feed" && shasum -a 256 -- *.zip *.exe *.deb *.tar.gz *.txt >SHA256SUMS)

no_tag
# gh keeps it a draft until all files are there.
gh release create "$tag" --repo "$repository" --target "$commit" --title "$version" --notes-file "$built/notes.md" "$feed"/*
[ "$(git ls-remote origin "refs/tags/$tag" | cut -f1)" = "$commit" ] || stop "published, but $tag on GitHub is not $commit"
echo "published  https://github.com/$repository/releases/tag/$tag"
