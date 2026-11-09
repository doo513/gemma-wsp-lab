#!/usr/bin/env python3
"""Download exact public b12211 API headers, verify Git blobs, build the probe.

Requires a C++17 compiler and the already downloaded official llama.cpp CPU
binary directory. Source inspection/probing is CPU inference, never training.
"""
from __future__ import annotations
import argparse
import hashlib
import pathlib
import subprocess
import urllib.request

HEADERS = {
    "llama.h": ("include/llama.h", "428f51f8df8bc8ae94b925e7d4756b7c033fc5de"),
    "ggml.h": ("ggml/include/ggml.h", "973aea25bc30cecd0447bb0cd4a48e1f54234f6d"),
    "ggml-backend.h": ("ggml/include/ggml-backend.h", "afb86338aac80da7c663b23bb5faf585f61a46b8"),
    "ggml-cpu.h": ("ggml/include/ggml-cpu.h", "dc6453c6eaa16667f720f987659ad42d03a403a2"),
    "ggml-opt.h": ("ggml/include/ggml-opt.h", "1c2ed79b77420e74fd3b81b83367109164380853"),
    "ggml-alloc.h": ("ggml/include/ggml-alloc.h", "81cce2e2a60778f5fe6d923a74b38f7fa47d7dcc"),
    "gguf.h": ("ggml/include/gguf.h", "b3a1e1230a06110a0a5f04469d849ac2000b467c"),
}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--backend",type=pathlib.Path,required=True)
    p.add_argument("--build-dir",type=pathlib.Path,default=pathlib.Path("astra_wsp_build"))
    args=p.parse_args()
    args.build_dir.mkdir(parents=True,exist_ok=True)
    for name,(source,sha) in HEADERS.items():
        with urllib.request.urlopen("https://raw.githubusercontent.com/ggml-org/llama.cpp/b12211/"+source,timeout=30) as response:
            data=response.read()
        actual=hashlib.sha1(f"blob {len(data)}\0".encode()+data).hexdigest()
        if not sha or actual != sha:
            raise ValueError(f"Upstream API blob mismatch for {name}: {actual}")
        (args.build_dir/name).write_bytes(data)
    output=args.build_dir/"astra_wsp_probe.so"
    source=pathlib.Path(__file__).with_name("astra_wsp_probe.cpp")
    subprocess.run(["g++","-O2","-shared","-fPIC","-std=c++17","-I",str(args.build_dir),
                    str(source),"-L",str(args.backend.resolve()),
                    "-Wl,-rpath,"+str(args.backend.resolve()),"-lllama","-lggml-base","-lggml","-o",str(output)],check=True)
    print(output.resolve())


if __name__=="__main__":
    main()
