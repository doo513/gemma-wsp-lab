"""Reduce local watch telemetry to timings, identifiers and tool outcomes only."""
import argparse
import csv
from collections import Counter
from pathlib import Path
import json
import math
import os
import sqlite3
import statistics

root=Path(__file__).resolve().parent
def dist(xs):
    x=sorted(xs)
    if not x: return None
    return dict(count=len(x),median=round(statistics.median(x),2),p95=round(x[math.ceil(len(x)*.95)-1],2),maximum=round(x[-1],2))
def write_csv(path,rows,fields):
    with path.open('w',encoding='utf-8-sig',newline='') as f:
        writer=csv.DictWriter(f,fields.split(),extrasaction='ignore',lineterminator='\n')
        writer.writeheader()
        writer.writerows(rows)
def analyse(path,resources,mode):
    study=json.loads(path.read_text(encoding='utf-8'))
    key=study['summary']['key']
    run=key.partition('@')[2]
    first,end=study['beats'][0]['at'],study['beats'][-1]['at']
    elapsed=study['beats'][-1]['elapsedMs']
    checked=[x for x in study['observer'] if first<=x['at']<=end]
    turns=[m for m in study['dialogue'] if m.get('passes') and m.get('run')==run and m['started']>=first and m['started']<=end+1500]
    base=Path(os.environ['APPDATA'])/'com.local.airi-companion'
    with sqlite3.connect((base/'library.sqlite3').as_uri()+'?mode=ro',uri=True) as db:
        chat=[(t,o,json.loads(d)) for t,o,d in db.execute("SELECT at,origin,detail FROM messages WHERE run=? AND role='assistant' AND origin in ('chat','study') AND length(detail)>0 ORDER BY seq",(run,))]
    turn_rows=[]
    for t in turns:
        receipt=min(chat,key=lambda c:abs(c[0]-t['at']),default=None)
        valid=bool(receipt and abs(receipt[0]-t['at'])<2500)
        detail=receipt[2] if valid else {}
        steps=detail.get('도구',[])
        q=next((x for x in study['qa'] if abs(t['at']-x['at'])<2500),{})
        turn_rows.append(dict(**{k:t.get(k)for k in ('readSeq','passes','passMs','images','tokens','cached','firstMs','elapsedMs','protocolRetry')},
            offsetMs=t['started']-first,origin=receipt[1] if valid else 'unknown',minute=q.get('minute',''),
            domFirstMs=detail.get('첫표시ms'),uiMs=detail.get('처리시간ms'),tools=t['tools'],
            toolStates=[s.get('상태') for s in steps],evidenceCounts=[len(s['근거']) if isinstance(s.get('근거'),list) else int(bool(s.get('근거'))) for s in steps]))
    write_csv(root/(mode+'-turns.csv'),turn_rows,'offsetMs origin minute readSeq passes passMs images tokens cached firstMs domFirstMs elapsedMs uiMs protocolRetry tools toolStates evidenceCounts')
    with resources.open(encoding='utf-8-sig') as f:
        hw=[x for x in csv.DictReader(f) if first<=int(x['at'])<=end]
    hardware={}
    if len(hw)>=2:
        seconds=(int(hw[-1]['at'])-int(hw[0]['at']))/1000
        for k in ('gpuMiB','gpuBusy','gpuPowerW','airiMiB','llamaMiB','systemFreeMiB'):
            hardware[k]=dist([float(x[k])for x in hw if x[k].strip().replace('.','').isdigit()])
        for k in ('airiCpuS','llamaCpuS'):
            hardware[k]=round(float(hw[-1][k])-float(hw[0][k]),2)
        hardware['durationSec']=round(seconds,2)
        hardware['coverage']=round(seconds*1000/(end-first),3)
        write_csv(root/(mode+'-resource.csv'),hw,'at airiCpuS llamaCpuS airiMiB llamaMiB systemFreeMiB gpuMiB gpuBusy gpuPowerW')
    deliver={k:v for k,v in study['summary'].items() if k!='key'}
    deliver.update({'wallSec':(end-first)/1000,'observerSeconds':sum(r['elapsedMs']for r in checked)/1000,
       'promptTokens':sum(r['tokens']for r in checked),'cached':sum(r['cached']for r in checked),
       'observerAgeAtCompletionMs':dist([r['at']-r['frameAtMs'] for r in checked if r.get('frameAtMs')]),
       'ageAtCompletionOver8s':sum(r['at']-r['frameAtMs']>8000 for r in checked if r.get('frameAtMs')),
       'dialogueAll':dict(turns=len(turns),calls=sum(t['passes'] for t in turns),tokens=sum(t['tokens']for t in turns),
         elapsed=dist([t['elapsedMs']for t in turns]),domFirstMs=dist([t['domFirstMs']for t in turn_rows if t['domFirstMs'] is not None]),
         tools=dict(Counter(v for t in turns for v in t['tools']))),'resources':hardware})
    (root/(mode+'-full.json')).write_text(json.dumps(deliver,ensure_ascii=False,indent=2)+'\n',encoding='utf8')
    for table in ['beats','observations','speech','questions']:
        csv_path=path.with_name(path.stem+'-'+table+'.csv')
        (root/(mode+'-'+table+'.csv')).write_bytes(csv_path.read_bytes())
    print(mode,elapsed,deliver['obs'],deliver['matched'],deliver['promptTokens'],deliver['dialogueAll'])

if __name__=='__main__':
    p=argparse.ArgumentParser()
    p.add_argument('report',type=Path)
    p.add_argument('resources',type=Path)
    p.add_argument('mode',choices=['live','vod','extra'])
    args=p.parse_args()
    analyse(args.report,args.resources,args.mode)
