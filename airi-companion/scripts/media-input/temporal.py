"""Isolated full-path VOD study with a local silent scoreboard, no external media."""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import time
import uuid

from bridge import main as run_bridge
from probe import ROOT

TARGET=ROOT/'src-tauri/target'
CONTROL=TARGET/'temporal-control'
RELEASE=Path(os.environ['LOCALAPPDATA'])/'AiriCompanionBuild/x86_64-pc-windows-msvc/release'


def fixture(path,alternate=False,shapes=False):
    # Pixel content only. No subtitle track or page title mentions the test values.
    def label(text, x, y, size, start=0, end=45, color='white'):
        return (f"drawtext=fontfile=arialbd.ttf:text='{text}':fontcolor={color}:fontsize={size}:"
                f"x={x}-tw/2:y={y}-th/2:enable='gte(t,{start})*lt(t,{end})'")
    filters=['drawbox=x=60:y=74:w=390:h=370:c=0x194C99:t=fill',
             'drawbox=x=510:y=74:w=390:h=370:c=0x9B2134:t=fill',
             label('BLUE',255,140,48),label('RED',705,140,48),
             label('2',255,300,174,0,29),label('4',255,300,174,29),
             label('1',705,300,174,0,9),label('3',705,300,174,9),
             "drawbox=x=0:y=445:w=960:h=95:c=0xECC74B:t=fill:enable='gte(t,18)*lt(t,20)'",
             label('REVIEW',480,492,58,18,20,'black')]
    if alternate:
        filters=filters[:4]+[
            label('7',255,300,174,0,11),label('9',255,300,174,11),
            label('7',705,300,174,0,32),label('10',705,300,174,32),
            "drawbox=x=240:y=2:w=480:h=69:c=white:t=fill:enable='gte(t,21)*lt(t,22.5)'",
            label('TIME OUT',480,35,44,21,22.5,'black')]
    if shapes:
        filters=[f"drawbox=x={x}:y={y}:w=165:h=165:c={color}:t=fill:enable='gte(t,{a})*lt(t,{b})'"
                 for a,b,x,y,color in [(0,9,90,180,'red'),(9,18,398,180,'lime'),
                    (18,27,710,45,'0x3060ff'),(27,45,90,340,'red')]]
    subprocess.run(['ffmpeg','-v','error','-y','-f','lavfi','-i','color=c=0x151D33:s=960x540:r=24:d=45',
        '-vf',','.join(filters),'-an','-c:v','libx264','-preset','veryfast','-threads','3','-g','24',
        '-movflags','+faststart','-pix_fmt','yuv420p',str(path)],
        cwd=Path(os.environ['WINDIR'])/'Fonts',check=True)


def main():
    ap=argparse.ArgumentParser()
    variant=ap.add_mutually_exclusive_group()
    variant.add_argument('--alternate',action='store_true')
    variant.add_argument('--shapes',action='store_true')
    ap.add_argument('--control',action='store_true',help='use the pre-change runner and extension snapshot')
    ap.add_argument('--policy',choices=['adaptive','demand'],default='adaptive')
    ap.add_argument('--out',type=Path,required=True)
    ap.add_argument('--port',type=int,default=18931)
    args=ap.parse_args()
    out=args.out.resolve()
    out.mkdir(exist_ok=True,parents=True)
    exe=(CONTROL if args.control else RELEASE)/'airi-runtime-bench.exe'
    ext=(CONTROL if args.control else ROOT)/'extension'
    clip=TARGET/('airi-temporal-alternate.mp4' if args.alternate else 'airi-temporal-silent.mp4')
    if args.shapes: clip=TARGET/'airi-temporal-shapes.mp4'
    if not clip.is_file(): fixture(clip,args.alternate,args.shapes)
    for port in [9935,args.port]:
        with socket.socket() as sock:
            sock.bind(('127.0.0.1',port))
    server=ROOT.parent/'screen-vision-benchmark/artifacts/runtime/cuda/llama-server.exe'
    model=next((Path.home()/'.cache/huggingface/hub/models--unsloth--gemma-4-E4B-it-GGUF/snapshots').rglob('gemma-4-E4B-it-Q4_K_M.gguf'))
    proj=model.parent/'mmproj-BF16.gguf'
    assert all(p.is_file() for p in (server,model,proj,exe))
    run=uuid.uuid4().hex
    profile=Path(os.environ['APPDATA'])/'com.local.airi-companion.runtimebench'/run
    profile.mkdir(parents=True)
    settings={'serverExecutable':str(server),'model':str(model),'mmprojPath':str(proj),
        'baseUrl':f'http://127.0.0.1:{args.port}/v1','voiceEnabled':False,'proactiveEnabled':False,
        'videoChatterEnabled':False,'beatObserverEnabled':True,'asrFallbackMode':'off','auditReplayEnabled':False}
    (profile/'settings.json').write_text(json.dumps(settings),encoding='utf-8')
    print('test profile',run,flush=True)
    proc=subprocess.Popen([str(exe)],env={**os.environ,'AIRI_BENCH_PHASE':'temporal-shapes' if args.shapes else 'temporal','AIRI_BENCH_PROFILE':run},
                          creationflags=subprocess.CREATE_NO_WINDOW)
    log=profile/'results.jsonl'
    def wait_for(event,timeout):
        deadline=time.monotonic()+timeout
        while time.monotonic()<deadline:
            if log.exists():
                for line in log.read_text(encoding='utf-8').splitlines():
                    try: row=json.loads(line)
                    except ValueError: continue
                    if row['kind']==event: return
                    if row['kind']=='error':raise RuntimeError(row['error'][:350])
            if proc.poll() is not None: raise RuntimeError('test app closed')
            time.sleep(.3)
        raise TimeoutError(event)
    try:
        wait_for('player_ready',185)
        os.environ['AIRI_TEST_SOCKET']='127.0.0.1:9935'
        os.environ['AIRI_TEST_BRIDGE']=(profile/'bridge-token.txt').read_text(encoding='utf-8').strip()
        run_bridge(clip,ext,lambda:wait_for('complete',115),args.policy)
        proc.wait(timeout=30)
        export_run(profile,out,'0.5.0' if args.control else args.policy)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=15)


def export_run(profile,out,policy):
    log=profile/'results.jsonl'
    out.mkdir(exist_ok=True,parents=True)
    data=[]
    for line in log.read_text(encoding='utf-8').splitlines():
        r=json.loads(line)
        if r['kind']=='timeline':
            print('bridge',r['frames'],'frames',r['bytes'],'bytes',r['positionMs'],'ms')
            for beat in r['beats']: print(beat['mediaPosMs'],beat['input'],beat['text'])
            data.append({k:v for k,v in r.items() if k not in ('run','at')})
        if r['kind']=='answer':
            print('answer',r.get('tools'),r.get('reply'))
            answer={k:v for k,v in r.items() if k not in ('steps','at','started')}
            answer['receipts']=[{'tool':s.get('tool'),'found':s.get('found'),'args':s.get('args'),
                                'times':[e['at'] for e in s.get('references') or []]} for s in r.get('steps') or []]
            data.append(answer)
    metrics=[json.loads(l) for l in (profile/'logs/agent-metrics.jsonl').read_text(encoding='utf8').splitlines()]
    results={'policy':policy,'events':data,
             'observationMetrics':[{k:v for k,v in r.items() if k not in ('requestId','run')} for r in metrics
                if r.get('lane')==1 and r.get('event')]}
    (out/'result.json').write_text(json.dumps(results,ensure_ascii=False,indent=2)+'\n',encoding='utf8')


if __name__=='__main__':
    main()
