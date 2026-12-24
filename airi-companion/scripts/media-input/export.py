"""Produce text-only evidence from two browser probe directories."""
import csv
import json
import sys
from pathlib import Path

dst = Path(sys.argv[1])
dst.mkdir(parents=True, exist_ok=True)
rows = []
for run, arg in enumerate(sys.argv[2:], 1):
    root = Path(arg)
    summary = (root/'summary.json').read_text(encoding='utf-8')
    (dst/f'run-{run}.json').write_text(summary,encoding='utf-8')
    for browser in json.loads(summary)['browsers']:
        data = json.loads((root/f'{browser}.json').read_text(encoding='utf-8'))
        for i, sample in enumerate(data['samples']):
            for method in ('canvas','direct'):
                row = {'run':run,'browser':browser,'index':i,'method':method,**sample[method]}
                for field in ('copyUs','raw','format','playerMs'):
                    row[field]=sample.get(field) if method=='direct' else None
                rows.append(row)
with (dst/'frames.csv').open('w',newline='',encoding='utf-8') as stream:
    writer=csv.DictWriter(stream,fieldnames=list(rows[0]),lineterminator='\n')
    writer.writeheader()
    writer.writerows(rows)
print(f'{len(rows)} measurements')
