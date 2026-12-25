"""Build a local, private fixture from the two dated field-study runs.
Run from airi-companion. Never commit the output or the model replies.
No image payloads, personal notes, or unrelated threads are read.
"""
import os, json, sqlite3
from pathlib import Path
root=Path('src-tauri/target/records-live')
session=Path(os.environ['APPDATA'])/'com.local.airi-companion'
def read(p):return sqlite3.connect(p.as_uri()+'?mode=ro',uri=True)
journal=read(session/'library.sqlite3')
items=[]
for v in ['vod','live']:
 summary=json.loads((Path(__file__).parent/(v+'.json')).read_text(encoding='utf-8'))
 x=json.loads((root/(summary['summary']['key']+'.json')).read_text(encoding='utf8'))
 video,run=x["summary"]["key"].split("@")
 sid=journal.execute("select thread from messages where run=? limit 1",(run,)).fetchone()[0]
 m=read(session/'memory'/(sid+'.sqlite3'))
 rows=[json.loads(j) for j, in m.execute("select body from events where json_extract(body,'$.appOrUrl') like ? order by seq",('%#'+run,))]
 msg=list(journal.execute("select role,body,at from messages where run=? and origin in ('study','chat') order by seq",(run,)))
 seen=set()
 def add(name,at,position,question,timeRefs=[],history=True):
  batch=[]
  for e in rows:
   if e['eventId'] in seen or e['eventType'] not in ('observation','asr','caption','start') or (e.get('interpretedAtMs') or e['observedAtMs'])>=at:continue
   seen.add(e['eventId'])
   batch.append({k:z for k,z in e.items() if k not in ('provenance','capture')})
  for e in batch:e["evidence"]=[] # No corresponding image assets in replay.
  h=[dict(role=r,content=t[:450]) for r,t,a in msg if a<at][-3:] if history else []
  items.append(dict(name=name,scope=dict(session=sid,episode=run,mediaKey='video:'+video.split('-',1)[1],generation=1,live=v=='live',positionMs=position,timeRefs=timeRefs,page=dict(observedFromMs=rows[0]['mediaPositionMs'])),question=question,history=h,events=batch))
 for i,q in enumerate(x['qa']):
  if q['minute'] not in ([4.5,7.5,10.5,12]if v=='vod' else [4.5,7.5]):continue
  t=next(a for r,s,a in msg if s==q['question'])
  pos=q['positionMs'] if v=='vod' else max(e['mediaPositionMs'] for e in rows if e['observedAtMs']<=t)
  add(v+str(q['minute']),t,pos,q['question'],[148000,158000]if q['minute']==7.5 else [])
 if v=='vod':
  text,t=next((s,a) for r,s,a in msg if s.startswith('이전에 컴퓨터'))
  add('ratio',t,740000,text)
  add('free',t,740000,'수업 전에 이미 컴퓨터과학을 배운 적 없는 학생들이 몇 퍼센트였지?',history=False)
  add('unknown',t,740000,'강의에서 소개한 우주왕복선 연료의 정확한 가격을 찾아 줘.',history=False)
  add('negative',t,740000,'아무것도 조회하지 말고 인사만 해 줘.',history=False)
print([(r['name'],len(r['events']),r['events'][0]['playbackGen']if r['events'] else None) for r in items])
(root/'case-data.json').write_text(json.dumps(items,ensure_ascii=False),encoding='utf8')
