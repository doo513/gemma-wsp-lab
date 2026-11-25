"""Download pinned embedding artifacts and verify their SHA-256 hashes."""
import hashlib
import json
from pathlib import Path
import urllib.request

ROOT = Path(__file__).parent / 'artifacts' / 'embedding-model'
REVISION = 'd79dfe1ab5a4cfc3dea352ac1cf12eed5308ba80'
FILES = {
    'google-embeddinggemma-2-q8_0.gguf': (303957152, '0e5ba9d40b3d87cf0cc6ac7eb68e4ba6ae86d60e147a00698ce5c912997d8152'),
    'mmproj-google-embeddinggemma-2-bf16.gguf': (982074720, 'd0c76bd41a2b7d1773e60e342e990152dfad3be64100edb8f6544a230799fd87'),
}

def sha256(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()

def main():
    ROOT.mkdir(parents=True, exist_ok=True)
    records = []
    for name, (size, digest) in FILES.items():
        target = ROOT / name
        if target.exists():
            if target.stat().st_size != size or sha256(target) != digest:
                raise RuntimeError('Existing artifact failed verification: ' + name)
        else:
            partial = target.with_suffix('.partial')
            offset = partial.stat().st_size if partial.exists() else 0
            url = f'https://huggingface.co/yan2026/embeddinggemma-2-GGUF/resolve/{REVISION}/{name}'
            request = urllib.request.Request(url, headers={'Range': f'bytes={offset}-'} if offset else {})
            with urllib.request.urlopen(request, timeout=120) as response:
                append = offset > 0 and response.status == 206
                with partial.open('ab' if append else 'wb') as out:
                    while chunk := response.read(8 * 1024 * 1024):
                        out.write(chunk)
            if partial.stat().st_size != size or sha256(partial) != digest:
                raise RuntimeError('Download failed verification: ' + name)
            partial.replace(target)
        records.append({'file': name, 'bytes': size, 'sha256': digest})
        print('Verified', name, flush=True)
    (ROOT / 'manifest.json').write_text(json.dumps({'repository': 'yan2026/embeddinggemma-2-GGUF', 'revision': REVISION, 'files': records}, indent=2), encoding='utf-8')

if __name__ == '__main__':
    main()
