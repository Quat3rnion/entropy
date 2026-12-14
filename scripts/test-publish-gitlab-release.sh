#!/usr/bin/env bash
# Focused test for the GitLab release publish script. The release
# description must state that the packages are built independently and
# are not covered by the GitHub signatures, and it must warn against
# reusing GitHub checksums for different bytes. The published file list
# stays unchanged.
set -euo pipefail
cd "$(dirname "$0")/.."

scratch="$(mktemp -d "${TMPDIR:-/arboretum}/entropy-publish-test.XXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT

stub="$scratch/stub"
mkdir -p "$stub"
cat > "$stub/curl" <<'SH'
#!/usr/bin/env bash
# Record the release payload of the --json call; accept every upload.
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  if [[ "${args[i]}" == "--json" ]]; then
    printf '%s' "${args[i+1]}" > "$STUB_PAYLOAD"
  fi
done
exit 0
SH
chmod +x "$stub/curl"

PATH="$stub:$PATH" STUB_PAYLOAD="$scratch/payload.json" \
CI_API_V4_URL="$scratch/api" CI_PROJECT_ID=1 CI_COMMIT_TAG=v9.9.9 \
CI_JOB_TOKEN=t CI_REGISTRY_IMAGE=registry.example/entropy \
  bash scripts/publish-gitlab-release.sh

payload="$(cat "$scratch/payload.json")"

# The file list is unchanged: the same five independently packaged files.
jq -e '
  [.assets.links[].name] == [
    "entropy-linux-x86_64.tar.gz",
    "entropy-x86_64.AppImage",
    "entropy-android.apk",
    "entropy-linux-x86_64.flatpak",
    "entropy-android-git-source.tar.gz"
  ]' <<< "$payload" > /dev/null || {
  echo 'Expected the unchanged five-file package list.' >&2
  exit 1
}

description="$(jq -r '.description' <<< "$payload")"
for phrase in \
  'built independently' \
  'not covered by the minisign signature' \
  'GitHub release' \
  'SHA256SUMS' \
  'bytes differ'; do
  grep -Fq -- "$phrase" <<< "$description" || {
    echo "The release description must state: $phrase" >&2
    exit 1
  }
done

echo 'GitLab release publish test OK.'
