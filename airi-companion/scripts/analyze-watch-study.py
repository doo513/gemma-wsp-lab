"""Audit a running AIRI --watch-study. Offline, read-only on app data.
Pass --since in Unix milliseconds and a private --out directory. Collect at
checkpoints before the rolling chat history expires. Only study replies are kept.
"""
import argparse
import csv
from collections import Counter
import json
import math
import os
import sqlite3
import statistics
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument('--since',type=int,required=True)
ap.add_argument('--out',type=Path,required=True)
ap.add_argument('--run',help='Only export this run ID, e.g. when reconnects fragment a watch')
ap.add_argument('--tail',type=int,default=1)
ap.add_argument('--questions',type=int,default=1)
args = ap.parse_args()
base = Path(os.environ["APPDATA"])/"com.local.airi-companion"
logs = Path(os.environ["LOCALAPPDATA"])/base.name/"logs"
args.out.mkdir(parents=True,exist_ok=True)

def read(path):
    return json.loads(path.read_text(encoding='utf-8'))

def save(path, payload):
    tmp=path.with_suffix('.tmp')
    tmp.write_text(json.dumps(payload,ensure_ascii=False,indent=2), encoding='utf-8')
    tmp.replace(path)

def dist(values):
    a=sorted(values)
    return dict(n=len(a),p50=statistics.median(a),p95=a[math.ceil(.95*len(a))-1],max=a[-1]) if a else {}

def changes(a):
    return [y-x for x,y in zip(a,a[1:])]

metrics=[]
for path in (logs/'agent-metrics.previous.jsonl',logs/'agent-metrics.jsonl'):
    if not path.exists(): continue
    for raw in path.read_text(encoding='utf-8').splitlines():
        try: r=json.loads(raw)
        except ValueError: continue
        if r['at']>=args.since: metrics.append(r)
history=read(base/'chat-history-v2.json') if (base/'chat-history-v2.json').exists() else []
library=base/'library.sqlite3'
study_history=[]
if library.exists():
    with sqlite3.connect(library.as_uri()+'?mode=ro',uri=True) as db:
        study_history=[dict(role=r,content=t,run=k,at=at) for r,t,k,at in db.execute(
            "select role,body,run,at from messages where origin='study' and at>=? order by seq",(args.since,))]
dbs=[p for p in (base/'memory').glob('*.sqlite3') if p.stat().st_mtime*1000>=args.since or p.with_name(p.name+'-wal').exists()]
events=[]
for path in dbs:
    with sqlite3.connect(path.as_uri()+'?mode=ro',uri=True) as db:
        events.extend(json.loads(row[0]) for row in db.execute(
            "select body from events where json_extract(body,'$.observedAtMs')>=? and json_extract(body,'$.eventType') in ('observation','visual_interpretation','tool_result','asr','caption','start') order by seq",(args.since,)))
events.sort(key=lambda e:e['observedAtMs'])
groups={}
current=None
for row in metrics:
    d=row.get('data',{})
    if row.get('kind')=='watch_study':
        if d.get('stage')=='ready':current=None
        if d.get('stage')=='watch':current=d['key']
        if d.get('key') and d['key']!=current: continue
    if current and (not row.get('run') or current.endswith('@'+row['run'])):groups.setdefault(current,[]).append(row)

for key,group in groups.items():
    mode,vid=key.split('-',1)
    if not all(c.isalnum() or c in '-_@' for c in key): continue
    vid,_,run=vid.partition('@')
    if args.run and args.run!=run: continue
    media_key='video:'+vid+('#'+run if run else '')
    messages=[m for m in study_history if m['run']==run] if run else history
    report=args.out/(key+'.json')
    old={q['minute']:q for q in read(report)['qa']} if report.exists() else {}
    study=[dict(**r['data'],at=r['at']) for r in group if r.get('kind')=='watch_study']
    beats=[x for x in study if x['stage']=='watch']
    qa=[x for x in study if x['stage']=='question']
    for q in qa:
        pairs=[b['content'] for a,b in zip(messages,messages[1:]) if a['role']=='user' and a['content']==q['question'] and b['role']=='assistant']
        q['answer']=old.get(q['minute'],{}).get('answer') or (pairs[-1] if pairs and not q['failed'] else None)
        q['receipts']=[e['summary'] for e in events if e['eventType']=='tool_result' and abs(e['observedAtMs']-q['at'])<2500 and any(e['summary'].startswith(t) for t in q['tools'])]
    # End the observation sample at the last player heartbeat. The response to
    # the final question may finish later and is reported independently.
    end=beats[-1]['at']
    obs=[e for e in events if e.get('appOrUrl')==media_key and e['eventType']=='observation'
         and (e.get('interpretedAtMs',0)>=beats[0]['at'] if run else e['observedAtMs']>=beats[0]['at']-1500) and e.get('interpretedAtMs',0)<=end]
    speech=[e for e in events if e.get('appOrUrl')==media_key and e['eventType'] in {'asr','caption'} and beats[0]['at']-1500<=e['observedAtMs']<=end]
    req=[r for r in group if r.get('kind')=='frame_request']
    rows=[r for r in group if r.get('lane')==1 and r.get('event') and r['at']<=end]
    req=[r for r in req if r['at']<=end]
    pos=[r['mediaPosMs'] for r in rows if isinstance(r.get('mediaPosMs'),int)]
    lat=[r['elapsedMs'] for r in rows]
    gaps=changes([r['started'] for r in rows])
    # The common record format stores stable asset IDs in evidence. Match the
    # observer's local IDs and timestamps against the same run's provenance.
    def stored_key(e):
        p=e.get('provenance') or {}
        if 'frames' in p and 'frameTimesMs' in p:
            return (e['mediaPositionMs'], tuple(p['frames']), tuple(p['frameTimesMs']))
        return (e['mediaPositionMs'],tuple(e['evidence']))
    remaining=Counter(map(stored_key,obs))
    by_id={e['eventId']:e for e in obs if e.get('eventId')}
    flags=[]
    for r in rows:
        # A model call can commit several rows or explicitly acknowledge
        # an unchanged sample. Keep call counts and persisted rows separate.
        if 'journalIds' in r:
            ids=r['journalIds']
            found=[by_id.pop(i,None) for i in ids]
            for e in found:
                if e: remaining[stored_key(e)]-=1
            flags.append(int(len(ids)==r.get('journalEntries') and all(found)))
            continue
        identity=(r['mediaPosMs'],tuple(r['frameIds']),tuple(r.get('evidenceTimesMs',[])))
        if remaining[identity]<=0:
            identity=(r['mediaPosMs'],tuple('frame-'+str(i) for i in r['frameIds']) or ('platform-'+str(r['mediaPosMs']),))
        flags.append(int(remaining[identity]>0))
        remaining[identity]-=1
    hits=sum(flags)
    s=dict(key=key,elapsed=beats[-1]['elapsedMs'],frames=[beats[0]['frames'],beats[-1]['frames']],captions=[beats[0]['captions'],beats[-1]['captions']],beats=len(beats),obs=len(rows),db=len(obs),matched=hits,with_image=sum(bool(r['frameIds']) for r in rows),distinct=len({i for r in rows for i in r['frameIds']}),backwards=sum(x<0 for x in changes(pos)),gapsMs=dist(gaps),latencyMs=dist(lat),proposed=sum(bool(r.get('visualProposed')) for r in rows),requests=len(req),returns=sum(bool(r.get('frameReturned')) for r in rows),finished=any(x['stage']=='complete' for x in study))
    s['receivedDelta']=s['frames'][1]-s['frames'][0]
    s['speech']=dict(Counter(e['eventType'] for e in speech))
    s['tools']=dict(Counter(t for q in qa for t in q['tools']))
    s['questions']=len(qa)
    s['firstMs']=dist([x['firstMs'] for x in qa if x.get('firstMs') is not None])
    s['domFirstMs']=dist([x['domFirstMs'] for x in qa if x.get('domFirstMs') is not None])
    s['passes']=sum(x['passes'] for x in qa if x.get('passes')) or None
    for q in qa:
        entry=next((r for r in reversed(group) if r.get('lane')==0 and r.get('readSeq')==q.get('readSeq') and 0<=q['at']-r['at']<2500),None)
        if entry:q['completeMs']=entry['elapsedMs']
    s['completeMs']=dist([q['completeMs']for q in qa if 'completeMs' in q])
    s['captureAgeMs']=dist([x['captureAgeMs'] for x in rows if x.get('captureAgeMs') is not None])
    s['modelFrameAgeMs']=dist([x['modelFrameAgeMs'] for x in rows if x.get('modelFrameAgeMs') is not None])
    for metric in ('binaryFrames','frameBytes','sceneSamples','asrLines','captionLines','chatLines'):
        if all(isinstance(b.get(metric),int) for b in beats):
            s[metric+'Delta']=beats[-1][metric]-beats[0][metric]
    attempts=rows+[r for r in group if r.get('kind')=='observation_incomplete' and r['at']<=end]
    s['batchSizes']=dict(Counter(len(r.get('frameIds',[])) for r in attempts))
    s['journalEntries']=sum(r.get('journalEntries',1) for r in rows)
    s['incompleteCalls']=len(attempts)-len(rows)
    s['incompleteFrameAttempts']=sum(len(r.get('missingFrameIds',[])) for r in attempts)
    s['skippedSamples']=sum(r.get('skippedFrames',0) for r in attempts)
    s['domChanges']=sum(r.get('domChanges') or 0 for r in attempts)
    s['observerInputTokens']=sum(r.get('tokens',0) for r in attempts)
    s['observerOutputTokens']=sum(r.get('mainOutputTokens',0) for r in attempts)
    s['spokenBatches']=sum(bool(r.get('speechExpected')) for r in attempts)
    s['speechRecorded']=sum(bool(r.get('speechRecorded')) for r in rows)
    s['chatStates']=dict(Counter(b.get('chatState','unreported') for b in beats))
    s['chatPeaks']={k:max(((b.get('chatStats') or {}).get(k,0) for b in beats),default=0)
                    for k in ('detected','forwarded','skipped','accepted','rejected','retained','bytes','evicted')}
    s['selectedSources']=dict(Counter(q.get('source') or 'unreported' for q in qa))
    s['sceneObservations']=sum(r.get('input')=='scene' for r in rows)
    s['pairedObservations']=sum(len(r.get('frameIds',[]))==2 for r in rows)
    s['imageInputs']=sum(len(r.get('frameIds',[])) for r in rows)
    s['observerCalls']=sum(x['calls'] for x in attempts)
    s['gateDecisions']=sum(bool(x.get('visualDecision')) for x in rows)
    s['wallMs']=end-beats[0]['at']
    s['ocrPositive']=sum(bool(r.get('ocrChars')) for r in rows)
    s['unmatchedInDb']=sum(max(n,0) for n in remaining.values())
    s['uniqueText']=len({e['summary'] for e in obs})
    s['sourceCounts']=dict(Counter(r['input'] for r in rows))
    save(report,dict(summary=s,beats=beats,qa=qa,observations=obs,observer=rows,requests=req,dialogue=[x for x in group if x.get('lane')==0]))
    def export(name,records,fields):
        with (args.out/(key+'-'+name+'.csv')).open('w',encoding='utf-8-sig',newline='') as f:
            w=csv.DictWriter(f,fieldnames=fields.split(),extrasaction='ignore')
            w.writeheader()
            w.writerows(records)
    export('observations',[dict(r,dbMatch=flag) for r,flag in zip(rows,flags)],
           'at started event input mediaPosMs frameIds evidenceTimesMs visualDecision visualProposed frameRequested frameReturned fusedSummary sampleAgeMs captureAgeMs frameAtMs modelFrameAgeMs ocrChars calls elapsedMs tokens cached mainOutputTokens tokenCap batchSize skippedFrames truncated closedRows missingFrameIds journalEntries journalIds domChanges speechExpected speechRecorded dbMatch')
    export('beats',beats,'at elapsedMs positionMs frames captions captionLines asrLines chatLines chatState chatStats binaryFrames frameBytes sceneSamples connectionSeq lastFrameInput bridgeVersion audioTrack audioContext pcmPackets pcmDropped asrFailures')
    export('questions',qa,'at elapsedMs minute failed firstMs domFirstMs completeMs passes frames tools readSeq protocolRetry plan source results verification reviewed')
    export('speech',speech,'observedAtMs mediaPositionMs eventType status playbackGen')
    print(json.dumps(s))
    if args.questions:
        for x in qa[-args.questions:]:
            print(x['minute'],x.get('tools'),x.get('frames'),x.get('firstMs'),
                  'FAILED' if x.get('failed') else (x['answer'] or '')[:600],x['receipts'])
    if args.tail:
        for x in obs[-args.tail:]:print(x['mediaPositionMs'],x['evidence'],x['summary'])
