"""Capability-gated image retrieval and finite-label scoring, not Decision Maker."""
import json
import math
from pathlib import Path
import subprocess
import time
import urllib.request
import benchmark as b

def embed(base, inputs):
    start=time.perf_counter()
    payload={'model':'embeddinggemma2','input':inputs,'encoding_format':'float'}
    request=urllib.request.Request(base+'/v1/embeddings',data=json.dumps(payload).encode(),headers={'Content-Type':'application/json'})
    with urllib.request.urlopen(request,timeout=120) as response: result=json.load(response)
    return [row['embedding'] for row in sorted(result['data'],key=lambda r:r['index'])],time.perf_counter()-start

def similarity(a,c):
    return sum(x*y for x,y in zip(a,c))/(math.sqrt(sum(x*x for x in a))*math.sqrt(sum(x*x for x in c)))

def main():
    folder=b.ART/'embedding';folder.mkdir(parents=True,exist_ok=True)
    records=[]
    for device in ['cpu','gpu']:
        output=folder/device;output.mkdir(exist_ok=True)
        binary=next((b.ART/'runtime/cuda').rglob('llama-server.exe'))
        argv=[str(binary),'-m',str(b.ART/'embedding-model/google-embeddinggemma-2-q8_0.gguf'),
            '--mmproj',str(b.ART/'embedding-model/mmproj-google-embeddinggemma-2-bf16.gguf'),
            '--embeddings','--pooling','mean','--host','127.0.0.1','--port','9933','--alias','embeddinggemma2',
            '-c','2048','-b','2048','-ub','2048','-np','1','--fit','off','-ngl','999' if device=='gpu' else '0','-t','6','--poll','0']
        if device=='cpu': argv+=['--no-mmproj-offload']
        log=(output/'server.log').open('w',encoding='utf-8')
        process=subprocess.Popen(argv,stdout=log,stderr=subprocess.STDOUT,creationflags=subprocess.CREATE_NO_WINDOW)
        result={'device':device,'argv':argv,'tests':[]}
        base='http://127.0.0.1:9933'
        try:
            for _ in range(120):
                if process.poll() is not None: raise RuntimeError('Embedding server exited; see server.log')
                try:
                    if b.json_get(base,'/health')['status']=='ok': break
                except Exception: pass
                time.sleep(1)
            else: raise TimeoutError('Embedding server startup timed out')
            with b.Monitor(process.pid,output/'resources.jsonl'):
                vectors,elapsed=embed(base,['task: search result | query: a blue circle'])
                result['text_probe']={'seconds':elapsed,'dimensions':len(vectors[0]),'finite':all(math.isfinite(x) for x in vectors[0])}
                selected=b.cases()
                image_vectors=[]
                for case in selected:
                    image=b.data_url(b.selected_frames(case,1)[0])
                    vectors,elapsed=embed(base,[{'content':[{'type':'image_url','image_url':{'url':image}}]}])
                    vector=vectors[0]
                    if len(vector)!=result['text_probe']['dimensions'] or not all(math.isfinite(x) for x in vector):
                        raise ValueError('Invalid image embedding')
                    image_vectors.append(vector)
                    result['tests'].append({'case':case['id'],'image_s':elapsed,'dimensions':len(vector)})
                labels=['A software dialog with a file save error code.', 'A table of monthly sales quantities.',
                        'Several blue circles and colored squares.', 'One blue circle in a movement observation screen.']
                label_vectors,label_time=embed(base,['task: search result | query: '+s for s in labels])
                categories=['ui','table','objects','temporal']
                for case,vector,record in zip(selected,image_vectors,result['tests']):
                    scores=[similarity(vector,label) for label in label_vectors]
                    record['scores']=scores
                    record['classification']=categories[max(range(4),key=lambda i:scores[i])]
                    record['classification_correct']=record['classification']==case['category']
                queries=[]
                for case in selected:
                    if case['category']=='ui': query=f"A file save error dialog displaying code {case['answer']}."
                    elif case['category']=='table': query=f"A monthly sales table with February quantity {case['answer']}."
                    elif case['category']=='objects': query=f"A screen with {case['answer']} blue circles."
                    else: query='A single blue circle on a movement observation screen.'
                    queries.append('task: search result | query: '+query)
                query_vectors,query_time=embed(base,queries)
                for i,(vector,record) in enumerate(zip(query_vectors,result['tests'])):
                    ranked=sorted(range(len(selected)),key=lambda j:-similarity(vector,image_vectors[j]))
                    record['retrieved']=[selected[j]['id'] for j in ranked[:3]]
                    record['retrieval_top1']=ranked[0]==i if selected[i]['category']!='temporal' else None
                    record['retrieval_top3']=i in ranked[:3] if selected[i]['category']!='temporal' else None
                result['label_batch_s']=label_time;result['query_batch_s']=query_time
                result['status']='passed'
                (output/'vectors.json').write_text(json.dumps({'images':image_vectors,'labels':label_vectors,'queries':query_vectors}),encoding='utf-8')
        except Exception as error:
            result['status']='unsupported_or_failed';result['error']=str(error)
            if hasattr(error,'read'):result['response']=error.read(3000).decode(errors='replace')
        finally:
            if process.poll() is None:
                process.terminate()
                try:process.wait(timeout=15)
                except subprocess.TimeoutExpired:process.kill();process.wait()
            log.close()
            (output/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding='utf-8')
            records.append(result)
            print('EMBEDDING',device,result['status'],result.get('error',''),flush=True)
    (folder/'results.json').write_text(json.dumps(records,ensure_ascii=False,indent=2),encoding='utf-8')

if __name__=='__main__':main()
