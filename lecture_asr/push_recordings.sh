#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: bash lecture_asr/push_recordings.sh \"/path/to/recordings\"" >&2
  exit 2
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

EXPECTED_BRANCH="asr/lecture-transcription"
CURRENT_BRANCH="$(git branch --show-current)"
if [[ "$CURRENT_BRANCH" != "$EXPECTED_BRANCH" ]]; then
  echo "Wrong branch: $CURRENT_BRANCH (expected $EXPECTED_BRANCH)" >&2
  exit 2
fi

SOURCE_DIR="$(realpath "$1")"
DEST_DIR="$REPO_ROOT/lecture_asr/recordings"
mkdir -p "$DEST_DIR"

missing=0
for n in $(seq 3 15); do
  source_file="$SOURCE_DIR/녹음 ($n).m4a"
  if [[ ! -f "$source_file" ]]; then
    echo "Missing: $source_file" >&2
    missing=1
  fi
done
if [[ "$missing" -ne 0 ]]; then
  echo "No files were copied. Place the 13 original M4A files in the source directory and retry." >&2
  exit 1
fi

git lfs install
for n in $(seq 3 15); do
  cp -f -- "$SOURCE_DIR/녹음 ($n).m4a" "$DEST_DIR/녹음 ($n).m4a"
done

git add -- lecture_asr/recordings
if git diff --cached --quiet; then
  echo "All 13 recordings are already committed; nothing to push."
  exit 0
fi

echo "Staged audio files:"
git lfs status
git commit -m "Add 13 lecture recordings for transcription"
git push -u origin "$EXPECTED_BRANCH"

echo
echo "Upload complete. GitHub Actions should start the lecture transcription workflow."
echo "Check: https://github.com/doo513/gemma-wsp-lab/actions"
