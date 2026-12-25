"""Export aggregate decisions only; do not export questions or model text."""
import csv
import json
from pathlib import Path
import sys

def rows(file):
    with open(file,encoding="utf-8-sig") as f:
        for line in f:
            if line.startswith('REPLAY '):
                yield json.loads(line[7:])

def compare(before, after, file):
    with open(file, 'w',encoding='utf-8',newline='') as out:
        w=csv.writer(out)
        w.writerow(['case','revision','calls','promptTokens','providers','status','retry','protocolError'])
        for label,path in [('before',before),('after',after)]:
            records=list(rows(path))
            assert len({r['case'] for r in records})==len(records)==10
            for r in records:
                w.writerow([r['case'],label,r['passes'],r['tokens'],'+'.join(s[0] for s in r['steps']),r['status'],r['retry'],bool(r['err'])])
            print(label,sum(r['passes']or 0 for r in records),sum(r['tokens']or 0 for r in records),
                  'explicit errors',sum(bool(r['err']) for r in records))
if __name__=='__main__':
    compare(*sys.argv[1:])
