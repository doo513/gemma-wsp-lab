"""Install the pinned CUDA runtime beside the benchmark, without changing PATH."""
import hashlib
import json
from pathlib import Path
import urllib.request
import zipfile

ROOT = Path(__file__).parent / 'artifacts/runtime'
ASSETS = {
    'llama-b12375-bin-win-cuda-12.4-x64.zip': '8b7bf8f3b5269531cbf00c52e4ee5d8b0c77cb4ea7af694ed3da3a34e47a7099',
    'cudart-llama-bin-win-cuda-12.4-x64.zip': '8c79a9b226de4b3cacfd1f83d24f962d0773be79f1e7b75c6af4ded7e32ae1d6',
}

def main():
    ROOT.mkdir(parents=True, exist_ok=True)
    for name, expected in ASSETS.items():
        archive = ROOT / name
        if not archive.exists():
            with urllib.request.urlopen(f'https://github.com/ggml-org/llama.cpp/releases/download/b12375/{name}', timeout=120) as response, archive.with_suffix('.partial').open('wb') as out:
                while block := response.read(8 * 1024 * 1024): out.write(block)
            archive.with_suffix('.partial').replace(archive)
        with archive.open('rb') as stream: actual = hashlib.file_digest(stream, 'sha256').hexdigest()
        if actual != expected: raise RuntimeError('Runtime checksum mismatch: ' + name)
        with zipfile.ZipFile(archive) as z:
            for member in z.infolist():
                if member.is_dir(): continue
                destination = (ROOT / 'cuda' / member.filename).resolve()
                if not destination.is_relative_to((ROOT / 'cuda').resolve()): raise ValueError('Unsafe archive path')
                destination.parent.mkdir(parents=True, exist_ok=True)
                with z.open(member) as source, destination.open('wb') as out:
                    while block := source.read(4 * 1024 * 1024): out.write(block)
        print('Verified and extracted', name, flush=True)
    (ROOT/'manifest.json').write_text(json.dumps({'tag':'b12375','sha256':ASSETS},indent=2),encoding='utf-8')

if __name__ == '__main__': main()
