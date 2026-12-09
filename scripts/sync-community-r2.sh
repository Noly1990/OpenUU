#!/usr/bin/env bash
set -euo pipefail

# Sync community config.json and image assets to Cloudflare R2 bucket `openuu-releases`.
# Usage:
#   ./scripts/sync-community-r2.sh                          # uses deploy/cloudflare-worker/community/
#   ./scripts/sync-community-r2.sh /path/to/community-dir   # custom dir containing config.json and assets/
#   ./scripts/sync-community-r2.sh --local                  # upload to local wrangler dev R2 instead of --remote

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKER_DIR="$ROOT_DIR/deploy/cloudflare-worker"
WRANGLER="$WORKER_DIR/node_modules/.bin/wrangler"
BUCKET="${OPENUU_R2_BUCKET:-openuu-releases}"

TARGET_FLAG="--remote"
SRC_DIR="$WORKER_DIR/community"

for arg in "$@"; do
  case "$arg" in
    --local)
      TARGET_FLAG="--local"
      ;;
    --remote)
      TARGET_FLAG="--remote"
      ;;
    *)
      SRC_DIR="$arg"
      ;;
  esac
done

if [ ! -x "$WRANGLER" ]; then
  echo "ERROR: wrangler not found at $WRANGLER. Run 'cd deploy/cloudflare-worker && npm install' first." >&2
  exit 1
fi

if [ ! -d "$SRC_DIR" ]; then
  echo "ERROR: Source directory does not exist: $SRC_DIR" >&2
  exit 1
fi

guess_content_type() {
  local lower
  lower="$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')"
  case "$lower" in
    *.png) echo "image/png" ;;
    *.jpg|*.jpeg) echo "image/jpeg" ;;
    *.webp) echo "image/webp" ;;
    *.gif) echo "image/gif" ;;
    *.svg) echo "image/svg+xml" ;;
    *.avif) echo "image/avif" ;;
    *.json) echo "application/json; charset=utf-8" ;;
    *) echo "application/octet-stream" ;;
  esac
}

CONFIG_FILE="$SRC_DIR/config.json"
if [ -f "$CONFIG_FILE" ]; then
  echo "==> Uploading community/config.json to R2 bucket '$BUCKET' ($TARGET_FLAG)..."
  (
    cd "$WORKER_DIR"
    "$WRANGLER" r2 object put "${BUCKET}/community/config.json" \
      --file "$CONFIG_FILE" \
      --content-type "application/json; charset=utf-8" \
      --cache-control "public, max-age=60" \
      "$TARGET_FLAG"
  )
else
  echo "NOTE: $CONFIG_FILE not found (copy config.example.json to config.json to customize)."
fi

ASSETS_DIR="$SRC_DIR/assets"
COUNT=0
if [ -d "$ASSETS_DIR" ]; then
  echo "==> Uploading assets from $ASSETS_DIR to r2://${BUCKET}/community/assets/ ($TARGET_FLAG)..."
  while IFS= read -r -d '' file; do
    rel="${file#"$ASSETS_DIR/"}"
    key="community/assets/${rel}"
    ctype="$(guess_content_type "$rel")"
    echo "  -> r2://${BUCKET}/${key} (${ctype})"
    (
      cd "$WORKER_DIR"
      "$WRANGLER" r2 object put "${BUCKET}/${key}" \
        --file "$file" \
        --content-type "$ctype" \
        --cache-control "public, max-age=3600" \
        "$TARGET_FLAG"
    )
    COUNT=$((COUNT + 1))
  done < <(find "$ASSETS_DIR" -type f ! -name '.DS_Store' -print0)
fi

echo "==> Done! Uploaded ${COUNT} asset(s) to R2 bucket '${BUCKET}' ($TARGET_FLAG)."
