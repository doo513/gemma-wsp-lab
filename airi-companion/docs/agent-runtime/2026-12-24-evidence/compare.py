"""Match public watch checkpoints with no caption or chat content exported."""
import argparse
import ast
import csv
import json
import math
import statistics
from collections import Counter
from pathlib import Path

here=Path(__file__).resolve().parent
old=here.parent/'2026-12-24-real-watch'
def read(folder,stem,table):
    with (folder/(stem+'-'+table+'.csv')).open(encoding='utf-8-sig') as f:
        return list(csv.DictReader(f))

def metric(values):
    a=sorted(values)
    if a: return dict(n=len(a),median=statistics.median(a),p95=a[math.ceil(len(a)*.95)-1],max=max(a))

def compile_watch(folder,stem,threshold):
    beats=read(folder,stem,'beats')
    last=next((row for row in beats if int(row['elapsedMs'])>=threshold),None)
    if not last: return None
    cutoff=int(last['at'])
    duration=int(last['elapsedMs'])
    start=beats[0]
    obs=[x for x in read(folder,stem,'observations') if int(x['at'])<=cutoff]
    speech=[x for x in read(folder,stem,'speech') if int(x['observedAtMs'])<=cutoff]
    q=[x for x in read(folder,stem,'questions') if float(x['minute'])<=threshold//60000]
    def dist(items,key):
        return metric(int(x[key]) for x in items if x.get(key))
    def total(key):return sum(int(x[key]) for x in obs)
    def delta(key):return int(last[key])-int(start[key]) if start.get(key) and last.get(key) else None
    totals=dict(observations=len(obs),calls=total('calls'),promptTokens=total('tokens'),
                observationSeconds=round(total('elapsedMs')/1000,3),frames=delta('frames'))
    return dict(elapsedMs=duration,wallMs=cutoff-int(start['at']),counts=totals,
                perMinute={k:round(v*60000/duration,2) for k,v in totals.items()},
                dbMatch=total('dbMatch'),images=sum(len(ast.literal_eval(x['frameIds'])) for x in obs),
                source=dict(Counter(x['input'] for x in obs)),captions=dict(Counter(x['eventType'] for x in speech)),
                motionBackwards=sum(int(a['mediaPosMs'])>int(b['mediaPosMs']) for a,b in zip(obs,obs[1:])),
                elapsedMsObserver=dist(obs,'elapsedMs'),cached=total('cached'),
                modelFrameAge=dist(obs,'modelFrameAgeMs'),cacheRatio=round(total('cached')/max(1,total('tokens')),3),
                firstMs=dist(q,'firstMs'),completeMs=dist(q,'completeMs'),domFirstMs=dist(q,'domFirstMs'),
                receiptDetails=[dict(minute=float(x['minute']),failed=x['failed'],tools=ast.literal_eval(x['tools'])) for x in q],
                frameBytes=delta('frameBytes'),binaryFrames=delta('binaryFrames'),sceneSamples=delta('sceneSamples'),
                observerRequests=sum(x.get('frameRequested')=='True' for x in obs),
                observerReturns=sum(x.get('frameReturned')=='True' for x in obs))

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--minutes',type=int,default=12)
    args=parser.parse_args()
    print(json.dumps({version+'-'+mode:compile_watch(folder,mode,args.minutes*60000)
                      for version,folder in [('0.6.0',old),('0.7.0',here)]
                      for mode in ('live','vod') if (folder/(mode+'-beats.csv')).exists()},indent=2))
