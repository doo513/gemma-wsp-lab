"""Compare VLM request latency with a separately scheduled image embedder."""
import importlib.util
import json
import subprocess
import threading
import time
import benchmark as b

spec=importlib.util.spec_from_file_location('embedding_benchmark',b.ROOT/'embedding-benchmark.py')
embedding=importlib.util.module_from_spec(spec);spec.loader.exec_module(embedding)

def main():
    supported=[r for r in json.loads((b.ART/'embedding/results.json').read_text(encoding='utf-8')) if r['status']=='passed']
    folder=b.ART/'coexistence';folder.mkdir(exist_ok=True)
    if not supported:
        (folder/'result.json').write_text(json.dumps({'status':'skipped','reason':'Neither CPU nor GPU image embeddings passed the capability gate.'},indent=2));return
    summary=json.loads((b.ART/'comparison/summary.json').read_text(encoding='utf-8'))
    best=min([r for r in summary if r['frames']==3 and 'e4b' in r['model']],key=lambda r:(-r['correct']/r['n'],r['first_answer_line_s']['median']))['model']
    results=[]
    with b.Server(best,folder/'vlm') as server, b.Monitor(server.process.pid,folder/'vlm-resources.jsonl'):
        b.stream_chat(server.base,best,b.selected_frames(b.cases()[0],1),b.cases()[0]['question'],False)
        for mode in [None]+supported:
            name='baseline' if mode is None else mode['device']
            process=None;log=None;stop=threading.Event();worker=None;background=[]
            record={'mode':name,'vlm':best,'requests':[]}
            try:
                if mode:
                    argv=mode['argv']
                    log=(folder/f'{name}-server.log').open('w',encoding='utf-8')
                    process=subprocess.Popen(argv,stdout=log,stderr=subprocess.STDOUT,creationflags=subprocess.CREATE_NO_WINDOW)
                    for _ in range(120):
                        if process.poll() is not None:raise RuntimeError('Co-resident embedder exited')
                        try:
                            if b.json_get('http://127.0.0.1:9933','/health')['status']=='ok':break
                        except Exception:pass
                        time.sleep(1)
                    else:raise TimeoutError('Co-resident embedder readiness timed out')
                    def observe():
                        i=0
                        while not stop.is_set():
                            started=time.perf_counter();case=b.cases()[i%20];i+=1
                            try:
                                _,elapsed=embedding.embed('http://127.0.0.1:9933',[{'content':[{'type':'image_url','image_url':{'url':b.data_url(b.selected_frames(case,1)[0])}}]}])
                                background.append({'seconds':elapsed,**b.process_memory(process.pid)})
                            except Exception as error:background.append({'error':str(error)});break
                            stop.wait(max(0,1-(time.perf_counter()-started)))
                    worker=threading.Thread(target=observe,daemon=True);worker.start()
                    time.sleep(2)
                for repeat in range(3):
                    for case in b.cases()[:5]:
                        result=b.stream_chat(server.base,best,b.selected_frames(case,1),case['question'],False)
                        record['requests'].append({'case':case['id'],'repeat':repeat,**result})
                record['status']='passed'
            except Exception as error:record['status']='failed';record['error']=str(error)
            finally:
                stop.set()
                if process and process.poll() is None:
                    process.terminate()
                    try:process.wait(timeout=10)
                    except subprocess.TimeoutExpired:process.kill();process.wait()
                if worker:worker.join(timeout=5)
                if log:log.close()
                record['background']=background;results.append(record)
                print('COEXISTENCE',name,record['status'],flush=True)
    (folder/'result.json').write_text(json.dumps(results,ensure_ascii=False,indent=2),encoding='utf-8')

if __name__=='__main__':main()
