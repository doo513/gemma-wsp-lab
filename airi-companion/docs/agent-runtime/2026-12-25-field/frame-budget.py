"""Summarize measured latency and replay a simple no-drop, one-observer queue."""
import csv, json, math, statistics
from pathlib import Path
root=Path(__file__).resolve().parent
rows=list(csv.DictReader((root/"frame-times.csv").open(encoding="utf-8")))
stress=[r for r in rows if r["kind"]=="stress"]
real=[r for r in rows if r["kind"]=="natural"]
assert all(int(r["out"])==240 and r["finish"]=="length" for r in stress)
assert all(int(r["peerOut"])==384 and float(r["overlapMs"])>0 for r in stress if r["parallel"]=="1")

def queue(n,service,rate=1.,seconds=60):
    """Constant interarrival, sequential worker. Process only complete batches."""
    ready=0
    worst=0
    written=0
    for j in range(n,int(rate*seconds)+1,n):
        ready=max((j-1)/rate,ready)+service
        worst=max(worst,ready-(j-n)/rate)
        if ready<=seconds: written=j
    return int(rate*seconds)-written,round(worst,3)

out=[]
for k in (1,2,3,4):
    for concurrent in [0,1]:
        subset=[r for r in stress if int(r['frames'])==k and int(r['parallel'])==concurrent]
        assert len(subset)>=4
        for field,budget in [('t64',64),('t96',96),('t128',128),('total',240)]:
            sec=[float(r[field])/1000 for r in subset]
            peak=max(sec)
            unready,age=queue(k,peak)
            out.append(dict(frames=k,peer=concurrent,tokenMark=budget,trials=len(sec),
                medianSec=round(statistics.median(sec),4),peakSec=peak,
                peakFirstSec=max(float(r['first'])for r in subset)/1000,
                peakFirstLineSec=max(float(r['firstLine'])for r in subset)/1000,
                targetPeriodSec=math.ceil(peak/.8*10)/10,
                meanSelectedFpsAt80pct=round(.8*k/peak,3),
                notCommittedBy60sAt1fps=unready,worstOldestFrameAgeSecAt1fps=age))
with (root/'frame-budget.csv').open('w',encoding='utf-8',newline='') as f:
    w=csv.DictWriter(f,fieldnames=list(out[0]))
    w.writeheader()
    w.writerows(out)
for r in out:
    if r['peer'] or r['tokenMark']==240: print(*(r[k] for k in ['frames','peer','tokenMark','medianSec','peakSec','peakFirstSec','targetPeriodSec','meanSelectedFpsAt80pct','notCommittedBy60sAt1fps']))
for r in real:
    print('short',r['frames'],r['parallel'],r['out'],r['total'],r['byPts'])
