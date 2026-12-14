#!/usr/bin/env bash
set -euo pipefail

: "${CI_API_V4_URL:?}" "${CI_PROJECT_ID:?}" "${CI_COMMIT_TAG:?}" "${CI_JOB_TOKEN:?}"
: "${CI_REGISTRY_IMAGE:?}"
api="$CI_API_V4_URL/projects/$CI_PROJECT_ID"
packages="$api/packages/generic/entropy/$CI_COMMIT_TAG"
files=(entropy-linux-x86_64.tar.gz entropy-x86_64.AppImage entropy-android.apk entropy-linux-x86_64.flatpak entropy-android-git-source.tar.gz)
links='[]'
for file in "${files[@]}"; do
  curl --fail-with-body --silent --show-error --header "JOB-TOKEN: $CI_JOB_TOKEN" \
    --upload-file "out/$file" "$packages/$file"
  links="$(jq --arg name "$file" --arg url "$packages/$file" \
    '. + [{name: $name, url: $url, direct_asset_path: ("/" + $name), link_type: "package"}]' <<< "$links")"
done
release="$(jq -n --arg tag "$CI_COMMIT_TAG" --arg image "$CI_REGISTRY_IMAGE:$CI_COMMIT_TAG" \
  --argjson links "$links" \
  '{tag_name: $tag, name: ("Entropy " + $tag), description: ("Controller image: `" + $image + "`\n\n" + "These packages are built independently on GitLab CI. They are not covered by the minisign signature or the build attestations of the GitHub release. Use the signed GitHub release files as the canonical downloads. Do not check these files against the GitHub SHA256SUMS: the bytes differ. The Windows installer is published only in the GitHub release."), assets: {links: $links}}')"
curl --fail-with-body --silent --show-error --header "JOB-TOKEN: $CI_JOB_TOKEN" \
  --json "$release" "$api/releases"
