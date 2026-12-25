from pathlib import Path
import os,re,json,statistics,sys
def costs(path,server):
 x=json.loads(path.read_text(encoding="utf8"))
 obs=x['observer']
 d={}
 for line in server.splitlines():
  m=re.search(r'^([\d.]+) I slot\s+(?:print_timing|release): id\s+1 \| task (\d+) \|\s*(.+)',line)
  if not m:continue
  ts,task,line=m.groups()
  v=ts.split('.')
  if len(v)<3:continue
  ms=int(v[-3])*1000+int(v[-2])+60000*int(v[-4] if len(v)>3 else 0)
  k=d.setdefault(task,{})
  if line.startswith('stop processing:'):
   z=re.search(r'n_tokens = (\d+)',line)
   if z:k.update(at=ms,n=int(z[1]))
  elif line.startswith('eval time'):
   k['out']=int(line.split('/')[1].split()[0])
  elif line.startswith('total time'):k['ms']=float(line.split('=')[1].split()[0])
  elif line.startswith('prompt eval time'):k['new']=int(line.split('/')[1].split()[0])
 tasks=[k for k in d.values() if len(k)==5]
 for t in tasks:t['in']=t['n']-t['out']+1
 offsets=[o['at']-t['at'] for o in obs for t in tasks if o['calls']==1 and t['in']==o['tokens'] and t['new']==o['tokens']-o['cached']]
 if not offsets:return {}
 anchor=max(offsets,key=lambda z:sum(abs(y-z)<160 for y in offsets))
 base=statistics.median(z for z in offsets if abs(z-anchor)<160)
 window=[t for t in tasks if x['beats'][0]['at']-300<=t['at']+base<=x['beats'][-1]['at']+20]
 return dict(calls=len(window),tokens=sum(t['in']for t in window),uncached=sum(t['new']for t in window),output=sum(t['out']for t in window),cap240=sum(t['out']==240 for t in window),serverSec=round(sum(t['ms']for t in window)/1000,2),aligned=sum(any(abs(o['at']-t['at']-base)<400 and t['in']==o['tokens'] for t in window)for o in obs if o['calls']==1),single=sum(o['calls']==1 for o in obs),offsetMs=base)

root=Path(__file__).parent
s=(Path(os.environ["LOCALAPPDATA"])/"com.local.airi-companion/logs/llama-server.log").read_text(encoding='utf8',errors='ignore')
chunks=s.split("listening on http")
for mode in sys.argv[1:]:
 for label,directory in [('before','records-live'),('after','dec25')]:
  path=next(Path('src-tauri/target',directory).glob(mode+'-*@run-*.json'))
  results=[costs(path,chunk) for chunk in chunks[-5:] if len(chunk)>10000]
  best=max(results,key=lambda z:z.get('aligned',0))
  print(mode,label,best)
  (root/(mode+'-'+label+'-cost.json')).write_text(json.dumps(best,indent=2),encoding='utf8')
