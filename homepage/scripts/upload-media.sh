#!/usr/bin/env bash
# Upload a local file to the public R2 bucket `nexus-media` (served at https://media.santa.build/<key>).
#
# Usage: upload-media.sh <local-file> [key]
#   key defaults to nexus/<basename of file>, e.g. nexus/nexus-demo-1080p60.mp4
#
# The file is copied to build-box (/tmp), uploaded there with the `cf` CLI (logged in on build-box,
# account-admin: it is the only place with Cloudflare credentials) and the temp file is removed.
# Content type comes from the extension (video/mp4 for .mp4). `cf r2 objects put` has no
# cache-control option and a 300 MB limit; the object is served with R2's default caching.
# Re-uploading the same key overwrites the object; edge copies may stay cached for a while.
set -euo pipefail

file=${1:?usage: upload-media.sh <local-file> [key]}
key=${2:-nexus/$(basename "$file")}
host=${BUILD_BOX:-root@build-box}
bucket=nexus-media
[ -f "$file" ] || { echo "no such file: $file" >&2; exit 1; }

case "$file" in
  *.mp4) type=video/mp4 ;;
  *.webm) type=video/webm ;;
  *.jpg|*.jpeg) type=image/jpeg ;;
  *.png) type=image/png ;;
  *.vtt) type=text/vtt ;;
  *) type=application/octet-stream ;;
esac

tmp=/tmp/upload-media.$$.$(basename "$file")
trap 'ssh "$host" rm -f "$tmp"' EXIT
scp -q "$file" "$host:$tmp"
ssh "$host" "export PATH=/opt/node/bin:\$PATH; cf r2 objects put '$key' --bucket-name $bucket --content-type $type --file '$tmp'"
echo "https://media.santa.build/$key"
