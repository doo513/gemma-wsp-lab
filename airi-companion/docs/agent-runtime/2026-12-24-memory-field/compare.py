from pathlib import Path
import csv,json,statistics as st,collections,os,sqlite3
from jsonschema import Draft202012Validator
root=Path(__file__).parent
old=root.parent/'2026-12-24-real-watch'
cache=Path('src-tauri/target/records-live')
base=Path(os.environ['APPDATA'])/'com.local.airi-companion'
def read(p):return json.loads(p.read_text(encoding='utf8'))
schema=Draft202012Validator(read(root.parent/'memory-records/record.schema.json'))
def db(p):return sqlite3.connect(p.as_uri()+'?mode=ro',uri=True)
lib=db(base/'library.sqlite3')
def aggregate(mode,run):
 x=read(next(cache.glob(mode+'-*@'+run+'.json')))
 a=x['summary']
 turns=[t for t in x['dialogue'] if t.get('passes') and t.get('run')==run]
 print(mode,a['elapsed'],a['finished'],len(turns))
 sid=lib.execute('select thread from messages where run=? limit 1',(run,)).fetchone()[0]
 mem=db(base/'memory'/(sid+'.sqlite3'))
 records=[json.loads(v) for v, in mem.execute('select body from memory_records where session=?',(sid,))]
 msgs=[json.loads(v) for v, in lib.execute("select body from memory_records where session=? and json_extract(body,'$.kind')='message'",(sid,))]
 turns_ids={t['requestId']for t in turns}
 end=x['beats'][-1]['at']
 notes=[v for v in records+msgs if (v["scope"].get("runId")==run and v['time']['recordedAtMs']<=end) or v['data'].get('turnId') in turns_ids or v['data'].get('taskId','').split('.')[0] in turns_ids]
 ids={v['id']for v in records+msgs}
 errors=sum(not schema.is_valid(v) for v in notes)
 tools=[v for v in notes if v['kind']=='tool']
 replies=[v for v in msgs if v['producer']=='assistant' and v['data']['turnId'] in turns_ids]
 lookup={v['id']:v for v in tools}
 audit=dict(valid=len(notes)-errors,invalid=errors,kinds=dict(collections.Counter(v['kind'] for v in notes)),replyReceipts=sum(any(k in lookup for k in m['refs']) for m in replies),replies=len(replies),toolResults=dict(collections.Counter(v['data']['outcome']for v in tools)),missingRefs=dict(collections.Counter(v['kind'] for v in notes for k in v['refs'] if k not in ids)))
 observations=x['observations']
 audit['eventIdsFound']=sum(e['eventId'] in ids for e in observations)
 audit['noProvenance']=sum('provenance' not in e for e in observations)
 audit['sameTimeAndPosition']=sum(abs(e['interpretedAtMs']-r['at'])<250 and e['mediaPositionMs']==r['mediaPosMs'] for e,r in zip(sorted(observations,key=lambda e:e['interpretedAtMs']),x['observer']))
 audit['unresolvedFrameIds']=sum(k not in ids for e in observations for k in e['evidence'] if k.startswith('frame-'))
 audit['fieldsByFrame']=dict(collections.Counter(key for v in notes if v['data'].get('channel')=='frame' for key in v['data']))
 print(audit)
 rows=[]
 for t in turns:
  ids_t=[i for i in tools if i['data']['turnId']==t['requestId']]
  q=next((q for q in x['qa'] if abs(q['at']-t['at'])<2400),{})
  rows.append(dict(minute=q.get('minute','manual'),tools=t['tools'],outcomes=[v['data']['outcome'] for v in ids_t],images=t['images'],passes=t['passes'],tokens=t['tokens'],ms=t['elapsedMs'],verification=t.get('verification'),reviewed=t.get('reviewed')))
 with (root/(mode+'-turns.csv')).open('w',encoding='utf-8-sig',newline='') as f:
  w=csv.DictWriter(f,fieldnames=list(rows[0]));w.writeheader();w.writerows(rows)
 ref=read(old/'comparison-12min.json')['0.6.0-'+mode]
 fixed=[t for t in rows if t['minute'] in [1,6,12]]
 out=dict(summary=a,records=audit,prior=ref,observer=dict(tokens=sum(e['tokens']for e in x['observer']),seconds=sum(e['elapsedMs']for e in x['observer'])/1000),fixedMedianMs=st.median(t['ms'] for t in fixed))
 (root/(mode+'.json')).write_text(json.dumps(out,ensure_ascii=False,indent=2),encoding='utf8')
 print(out['observer'],out['fixedMedianMs'],ref['completeMs'],ref['counts'])

if __name__=='__main__':
 import sys
 aggregate(sys.argv[1],sys.argv[2])
