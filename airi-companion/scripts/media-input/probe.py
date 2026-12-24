"""Run isolated browser tests with synthetic media. No AIRI or user profile required."""
import argparse
from contextlib import contextmanager
import functools
import http.server
import json
import math
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import tempfile
import threading
from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
DEFAULT = ROOT / 'src-tauri/target/media-poc-browsers'


class LocalOnly(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        try:
            super().do_GET()
        except (ConnectionResetError, BrokenPipeError, ConnectionAbortedError):
            pass


@contextmanager
def fixtures(clip=None):
    with tempfile.TemporaryDirectory(prefix='airi-input-') as td:
        folder = Path(td)
        (folder/'index.html').write_text('<!doctype html><title>AIRI fixture</title><video muted width="640" height="360"></video>',encoding='utf-8')
        shutil.copyfile(ROOT/'extension/frame-provider.js',folder/'provider.js')
        if clip is not None:
            shutil.copyfile(clip,folder/'clip.mp4')
        else:
            subprocess.run(['ffmpeg','-hide_banner','-loglevel','error','-f','lavfi',
            '-i','testsrc2=s=1280x720:r=30','-t','10','-an','-c:v','libx264','-preset','veryfast',
            '-profile:v','baseline','-level','3.1','-pix_fmt','yuv420p','-g','30',
            '-movflags','+frag_keyframe+empty_moov+default_base_moof',str(folder/'clip.mp4')],check=True)
        servers=[]
        try:
            for _ in range(2):
                srv=http.server.ThreadingHTTPServer(('127.0.0.1',0),functools.partial(LocalOnly,directory=td))
                servers.append(srv)
                threading.Thread(target=srv.serve_forever,daemon=True).start()
            yield [f'http://127.0.0.1:{s.server_port}' for s in servers]
        finally:
            for s in servers:
                s.shutdown()
                s.server_close()


def dist(items):
    a=sorted(items)
    return dict(n=len(a),p50=statistics.median(a),p95=a[math.ceil(.95*len(a))-1]) if a else {}


def summarize(data):
    rows=data['samples']
    summary={k:v for k,v in data.items() if k!='samples'}
    for path in ('direct','canvas'):
        summary[path]={k:dist(r[path][k] for r in rows) for k in ('totalUs','acquireUs','drawUs','encodeUs','binary','legacy')}
    summary['reductionPct']=round(100*(1-sum(r['direct']['binary'] for r in rows)/sum(r['direct']['legacy'] for r in rows)),2)
    summary['videoFrameCount']=sum(r['direct']['path']=='video_frame' for r in rows)
    summary['timestampDeltaMs']=dist(abs(r['direct']['pts']-r['direct']['frameMs']) for r in rows if r['direct']['frameMs'] is not None)
    summary['selectedTimestampMismatches']=sum(r['direct']['selectedMs'] != r['direct']['pts'] for r in rows)
    summary['playerVsPresentationMs']=dist(abs(r['playerMs']-r['direct']['pts']) for r in rows)
    summary['copyUs']=dist(r['copyUs'] for r in rows if 'copyUs' in r)
    summary['rawBytes']=dist(r['raw'] for r in rows if 'raw' in r)
    return summary


def main():
    p=argparse.ArgumentParser()
    p.add_argument('--browsers',nargs='+',default=['chrome','msedge','firefox'])
    p.add_argument('--samples',type=int,default=40)
    p.add_argument('--out',type=Path,default=ROOT/'src-tauri/target/media-probe')
    args=p.parse_args()
    if DEFAULT.exists():
        os.environ.setdefault('PLAYWRIGHT_BROWSERS_PATH',str(DEFAULT))
    args.out.mkdir(parents=True,exist_ok=True)
    results={'os':platform.platform(),'sample':'1280x720 AVC baseline 30 fps, silent, headless','browsers':{}}
    with fixtures() as (url,foreign), sync_playwright() as pw:
        for name in args.browsers:
            b=None
            try:
                b=pw.firefox.launch() if name=='firefox' else pw.chromium.launch(channel=name)
                page=b.new_page()
                page.goto(url)
                page.add_script_tag(url=url+'/provider.js')
                data=page.evaluate((HERE/'probe.js').read_text(encoding='utf-8'),{'samples':args.samples,'foreign':foreign})
                data['version']=b.version
                (args.out/(name+'.json')).write_text(json.dumps(data,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
                summary=summarize(data)
                print(name, b.version, 'direct', summary['direct']['totalUs'],'canvas',summary['canvas']['totalUs'],
                      'mse',data['mse'],'crossOrigin',data['crossOrigin'],'saved',summary['reductionPct'],flush=True)
                results['browsers'][name]=summary
            except Exception as exc:
                print(name,str(exc)[:650],flush=True)
                results['browsers'][name]={'error':type(exc).__name__}
            finally:
                if b: b.close()
    (args.out/'summary.json').write_text(json.dumps(results,indent=2)+'\n',encoding='utf-8')
    if any('error' in r for r in results['browsers'].values()):
        raise SystemExit(1)


if __name__=='__main__':
    main()
