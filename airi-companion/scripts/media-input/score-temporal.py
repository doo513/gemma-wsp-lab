"""Evaluate the temporal fixture runs. Only scored here, never used for routing.
Scene hit = an observed frame in the first 1.5 seconds of a known state.
Text correctness and causal interpretation require reading the actual responses.
"""
import json
import statistics
import sys
from pathlib import Path


def analyze(p):
    data=json.loads(p.read_text(encoding='utf8'))
    timeline,answer=data['events']
    metrics=data['observationMetrics']
    starts=[0,9000,18000,20000,29000]
    if p.parent.name.startswith('holdout'): starts=[0,11000,21000,22500,32000]
    if p.parent.name.startswith('shapes'): starts=[0,9000,18000,27000]
    ts=[v for row in metrics for v in row.get('evidenceTimesMs',[])]
    delays=[min((t-s for t in ts if s<=t<s+1500),default=None) for s in starts]
    ages=[m['modelFrameAgeMs'] for m in metrics if m.get('modelFrameAgeMs') is not None]
    elapsed=sum(m['elapsedMs'] for m in metrics)
    return {
        'case':p.parent.name,'positionMs':timeline['positionMs'],'captions':timeline['captions'],
        'frames':timeline['frames'],'bytes':timeline['bytes'],'observations':len(metrics),
        'covered':sum(t is not None for t in delays),'states':len(starts),'delayMs':delays,
        'imageInputs':sum(len(m['frameIds']) for m in metrics),
        'observerCalls':sum(m['calls'] for m in metrics),
        'observerPromptTokens':sum(m['tokens'] for m in metrics),
        'observerTotalMs':elapsed,'processingTimePerPlaybackSecond':round(elapsed/timeline['positionMs'],3),
        'observationP50Ms':statistics.median(m['elapsedMs'] for m in metrics) if metrics else None,
        'frameAgeAtSubmitP50Ms':statistics.median(ages) if ages else None,
        'frameAgeAtSubmitMaxMs':max(ages,default=None),
        'answerMs':answer['elapsedMs'],'tools':answer.get('tools'),
        'receipts':answer.get('receipts',[]),
    }


if __name__=='__main__':
    folder=Path(sys.argv[1])
    print(json.dumps([analyze(p) for p in sorted(folder.glob('*/result.json'))],
                     ensure_ascii=False,indent=2))
