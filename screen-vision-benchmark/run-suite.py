"""Rotate model order over five rounds. Restore the original service on exit."""
import json
import os
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
import benchmark as b

def restore():
    try:
        b.json_get('http://127.0.0.1:9931','/health')
        print('Original endpoint is already running; no duplicate started.',flush=True)
        return
    except Exception: pass
    spec=json.loads((b.ART/'original-server.json').read_text(encoding='utf-8-sig'))
    log=(b.ART/'restored-server.log').open('w',encoding='utf-8')
    p=subprocess.Popen([spec['ExecutablePath'],'serve','-hf','unsloth/gemma-4-E4B-it-GGUF:Q4_K_M'],stdout=log,stderr=subprocess.STDOUT,creationflags=subprocess.CREATE_NO_WINDOW)
    (b.ART/'restored-server-pid.txt').write_text(str(p.pid))
    print('Restored original server process',p.pid,flush=True)

def main():
    try:
        names=['google-e4b','unsloth-e4b','unsloth-e2b']
        for round_index in range(5):
            order=names[round_index%3:]+names[:round_index%3]
            for name in order:
                print('ROUND',round_index,'MODEL',name,flush=True)
                command=[sys.executable,str(b.ROOT/'benchmark.py'),'--run','comparison','--models',name,'--repeats','1','--repeat-offset',str(round_index)]
                subprocess.run(command,check=True,cwd=b.ROOT)
        b.summarize('comparison')
        subprocess.run([sys.executable,str(b.ROOT/'embedding-benchmark.py')],check=True,cwd=b.ROOT)
        subprocess.run([sys.executable,str(b.ROOT/'endurance.py'),'--seconds','1800'],check=True,cwd=b.ROOT)
    finally:
        restore()

if __name__=='__main__': main()
