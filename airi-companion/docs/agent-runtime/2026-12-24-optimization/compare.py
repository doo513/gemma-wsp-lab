"""Compare equally many valid play checkpoints. No video, user text or model content is exported."""
from pathlib import Path
from statistics import median
import csv
import json
import math

folder = Path(__file__).resolve().parent

def rows(prefix, name):
    with (folder / f"{prefix}-{name}.csv").open(encoding="utf-8-sig") as f:
        return list(csv.DictReader(f))

def distribution(arr):
    return dict(n=len(arr), p50=median(arr), p95=sorted(arr)[math.ceil(.95*len(arr))-1], max=max(arr))

def summary(prefix):
    beats = rows(prefix, "beats")
    end = next(b for b in beats if int(b['elapsedMs'])>=1_110_000)
    cutoff = int(end['at'])
    obs = [r for r in rows(prefix,'observations') if int(r['at'])<=cutoff]
    speech = [int(r['mediaPositionMs']) for r in rows(prefix,'speech')
              if r['eventType']=='asr' and int(r['observedAtMs'])<=cutoff]
    qs = [r for r in rows(prefix,'questions') if int(r['minute'])<=18]
    started = [int(r['started']) for r in obs]
    stats = dict(confirmedMs=int(end['elapsedMs']), wallMs=cutoff-int(beats[0]['at']),
        frameDelta=int(end['frames'])-int(beats[0]['frames']),observations=len(obs),
        frameIds=len(set(r['frameIds'] for r in obs)), dbMatches=sum(int(r['dbMatch']) for r in obs),
        asr=len(speech), observerMs=distribution([int(r['elapsedMs']) for r in obs]),
        observationIntervalMs=distribution([y-x for x,y in zip(started,started[1:])]),
        firstMs=distribution([int(r['firstMs']) for r in qs]),
        jumpsBackwards=sum(int(x['mediaPosMs'])>int(y['mediaPosMs']) for x,y in zip(obs,obs[1:])))
    if 'captureAgeMs' in obs[0]:
        age=[int(r['captureAgeMs'])+int(r['elapsedMs']) for r in obs]
        stats.update(ageAtObservationCompletionMs=distribution(age),olderThan8s=sum(t>8000 for t in age),
                     firstDomMs=distribution([int(r['domFirstMs']) for r in qs]),
                     completeMs=distribution([int(r['completeMs']) for r in qs]))
    return stats

if __name__ == '__main__':
    result={'0.3.0':summary('../2026-12-24-study/live'),'0.4.1':summary('live-041')}
    print(json.dumps(result,indent=2))
