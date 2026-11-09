#!/usr/bin/env python3
"""Fetch exactly the official text backbone GGUF, without a multimodal projector."""

import argparse
import hashlib
import json
from datetime import datetime, timezone
from pathlib import Path


MODELS = {
    "e2b": ("google/gemma-4-E2B-it-qat-q4_0-gguf", "gemma-4-E2B_q4_0-it.gguf", None),
    "e4b": ("google/gemma-4-E4B-it-qat-q4_0-gguf", "gemma-4-E4B_q4_0-it.gguf",
            "676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee"),
    "12b": ("google/gemma-4-12B-it-qat-q4_0-gguf", "gemma-4-12b-it-qat-q4_0.gguf",
            "93567e57a8fe10b23569b9d9ec38cd005deedf71e29477c421a4b83f418a538b"),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", choices=list(MODELS), required=True)
    parser.add_argument("--local-dir", required=True)
    parser.add_argument("--sha256", action="store_true", help="Read the whole multi-GB file for a full SHA-256")
    parser.add_argument("--revision", help="Pin an exact Hugging Face commit SHA; omit to resolve latest")
    args = parser.parse_args()
    try:
        from huggingface_hub import HfApi, hf_hub_download
    except ImportError as exc:
        raise SystemExit("Install the downloader first: python -m pip install -U huggingface_hub") from exc
    repo, filename, expected_sha = MODELS[args.size]
    commit = HfApi().model_info(repo, revision=args.revision).sha
    if not commit:
        raise SystemExit("Could not resolve source revision")
    if args.revision and commit != args.revision:
        raise SystemExit(f"Resolved a different model revision: {commit}")
    path = Path(hf_hub_download(repo_id=repo, filename=filename, revision=commit, local_dir=args.local_dir))
    with path.open("rb") as fh:
        if fh.read(4) != b"GGUF":
            raise SystemExit("Download is not a GGUF file")
    sha = None
    if args.sha256:
        digest = hashlib.sha256()
        with path.open("rb") as fh:
            for part in iter(lambda: fh.read(4 * 1024 * 1024), b""):
                digest.update(part)
        sha = digest.hexdigest()
        if expected_sha and sha != expected_sha:
            raise SystemExit(f"SHA256 mismatch against official published GGUF checksum: {sha}")
    receipt = {"model": args.size, "repo": repo, "revision": commit, "filename": filename,
               "path": str(path.resolve()), "size_bytes": path.stat().st_size, "sha256": sha,
               "downloaded_utc": datetime.now(timezone.utc).isoformat(),
               "verified_file_content": bool(expected_sha and sha == expected_sha),
               "note": "Checksum verification does not imply successful generation or higher capability"}
    out = Path(args.local_dir) / "download_receipt.json"
    out.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(receipt, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
