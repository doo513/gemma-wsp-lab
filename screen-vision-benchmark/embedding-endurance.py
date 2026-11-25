"""Long-run embedding observation/recording with E4B reserved for questions."""
import argparse
from collections import deque
import json
import statistics
import subprocess
import sys
import threading
import time
import benchmark as b
import coexistence

def expected_for(case, step):
    number=int(case['id'].split('-')[1])
    if case['category']=='ui':return 'E'+str(130+number*11+step)
    if case['category']=='table':return str(240+number*5+step)
    if case['category']=='objects':return str(2+number)
    return '1'

def main():
    parser=argparse.ArgumentParser();parser.add_argument('--seconds',type=int,default=1800);args=parser.parse_args()
    coexistence.main()
    folder=b.ART/'endurance';folder.mkdir(exist_ok=True)
    embedding_results=json.loads((b.ART/'embedding/results.json').read_text(encoding='utf-8'))
    coexist=json.loads((b.ART/'coexistence/result.json').read_text(encoding='utf-8'))
    available=[r for r in embedding_results if r['status']=='passed' and isinstance(coexist,list)
               and any(c['mode']==r['device'] and c['status']=='passed' for c in coexist)]
    if not available:
        (folder/'manifest.json').write_text(json.dumps({'status':'blocked','elapsed_s':0,'reason':'No image embedder passed both standalone and coexistence checks. E4B observation was not substituted.'},indent=2),encoding='utf-8')
        print('ENDURANCE_BLOCKED: embedding capability gate failed',flush=True);return
    # Prefer CPU if it meets the one-second observation budget; otherwise use the fastest supported path.
    fast_cpu=[r for r in available if r['device']=='cpu' and statistics.median(t['image_s'] for t in r['tests'])<=1]
    embed_config=fast_cpu[0] if fast_cpu else min(available,key=lambda r:statistics.median(t['image_s'] for t in r['tests']))
    summary=json.loads((b.ART/'comparison/summary.json').read_text(encoding='utf-8'))
    name=min([r for r in summary if r['frames']==3 and 'e4b' in r['model']],key=lambda r:(-r['correct']/r['n'],r['first_answer_line_s']['median']))['model']
    all_cases=b.cases();buffer=deque(maxlen=60);pending=deque();lock=threading.Lock();write_lock=threading.Lock();stop=threading.Event()
    counts={'captured':0,'evicted_frames':0,'dropped_questions':0,'observations':0,'questions':0}
    embed_process=None;embed_log=None
    with b.Server(name,folder/name) as server, b.Monitor(server.process.pid,folder/'resources.jsonl'):
        try:
            embed_log=(folder/'embedding-server.log').open('w',encoding='utf-8')
            embed_process=subprocess.Popen(embed_config['argv'],stdout=embed_log,stderr=subprocess.STDOUT,creationflags=subprocess.CREATE_NO_WINDOW)
            for _ in range(120):
                if embed_process.poll() is not None:raise RuntimeError('Embedder exited during startup')
                try:
                    if b.json_get('http://127.0.0.1:9933','/health')['status']=='ok':break
                except Exception:pass
                time.sleep(1)
            else:raise TimeoutError('Embedding startup timeout')
            labels=['A software dialog with a file save error code.','A table of monthly sales quantities.',
                    'Several blue circles and colored squares.','One blue circle in a movement observation screen.']
            label_vectors,_=coexistence.embedding.embed('http://127.0.0.1:9933',['task: search result | query: '+s for s in labels])
            categories=['ui','table','objects','temporal']
            b.stream_chat(server.base,name,b.selected_frames(all_cases[0],1),all_cases[0]['question'],False)
            start=time.perf_counter();worker_errors=[]
            with (folder/'requests.jsonl').open('w',encoding='utf-8') as out, (folder/'visual-memory.jsonl').open('w',encoding='utf-8') as memory, b.Monitor(embed_process.pid,folder/'embedding-resources.jsonl'):
                def append(record):
                    with write_lock:out.write(json.dumps(record,ensure_ascii=False)+'\n');out.flush()
                def capture():
                    next_capture=start;next_question=start+10
                    while not stop.is_set():
                        now=time.perf_counter();elapsed=now-start
                        if elapsed>=args.seconds:break
                        if now>=next_capture:
                            case=all_cases[int(elapsed//6)%len(all_cases)];step=int(elapsed)%6;path=b.FIX/case['frames'][step]
                            frame={'case':case,'step':step,'path':path,'at':now,'bytes':path.read_bytes()}
                            with lock:
                                if len(buffer)==buffer.maxlen:counts['evicted_frames']+=1
                                buffer.append(frame);counts['captured']+=1
                            next_capture+=.5
                        if now>=next_question:
                            with lock:
                                if buffer:
                                    if len(pending)>=2:pending.popleft();counts['dropped_questions']+=1
                                    pending.append({'at':now,'frame':dict(buffer[-1])})
                            next_question+=15
                        stop.wait(.02)
                def observe():
                    last_done=None
                    while not stop.is_set():
                        now=time.perf_counter();elapsed=now-start
                        if elapsed>=args.seconds:break
                        if int(elapsed//300)%2==0:stop.wait(.1);continue
                        with lock:frame=dict(buffer[-1]) if buffer else None
                        if not frame:stop.wait(.05);continue
                        try:
                            vectors,latency=coexistence.embedding.embed('http://127.0.0.1:9933',[{'content':[{'type':'image_url','image_url':{'url':b.data_url(frame['path'])}}]}])
                            vector=vectors[0];scores=[coexistence.embedding.similarity(vector,v) for v in label_vectors]
                            ranking=sorted(range(4),key=lambda i:-scores[i])
                            margin=scores[ranking[0]]-scores[ranking[1]]
                            predicted=categories[ranking[0]] if scores[ranking[0]]>=0 and margin>=.02 else 'unknown'
                            finished=time.perf_counter()
                            record={'kind':'observation','model':'embeddinggemma2','device':embed_config['device'],'elapsed_s':now-start,
                                'observation_on':True,'case':frame['case']['id'],'step':frame['step'],'classification':predicted,
                                'correct':predicted==frame['case']['category'],'embedding_s':latency,'evidence_age_at_completion_s':finished-frame['at'],
                                'observation_completion_gap_s':finished-last_done if last_done else None,'scores':scores,
                                'cosine_margin':margin,'abstained':predicted=='unknown'}
                            append(record)
                            memory.write(json.dumps({'captured_elapsed_s':frame['at']-start,'classified_elapsed_s':finished-start,
                                'frame':frame['path'].name,'category':predicted,'category_is_model_inference':True,
                                'event_text':f'화면 유형을 {predicted}로 분류함.','vector':vector},ensure_ascii=False)+'\n');memory.flush()
                            with lock:counts['observations']+=1
                            last_done=finished
                        except Exception as error:worker_errors.append(str(error));stop.set();break
                        stop.wait(max(0,1-(time.perf_counter()-now)))
                capture_worker=threading.Thread(target=capture,daemon=True);observer=threading.Thread(target=observe,daemon=True)
                capture_worker.start();observer.start();last_progress=start
                try:
                    while time.perf_counter()-start<args.seconds and not stop.is_set():
                        now=time.perf_counter()
                        with lock:user=pending.popleft() if pending else None
                        if not user:time.sleep(.03);continue
                        frame=user['frame'];case=frame['case'];question=case['question']
                        if case['category']=='temporal':question='가장 마지막 화면에 파란색 원은 몇 개인가요? 숫자만 답하세요.'
                        result=b.stream_chat(server.base,name,[frame['path']],question,False)
                        result.update({'kind':'question','model':name,'elapsed_s':now-start,'observation_on':int((now-start)//300)%2==1,
                            'case':case['id'],'step':frame['step'],'expected':expected_for(case,frame['step']),
                            'correct':result.get('answer')==expected_for(case,frame['step']),'queue_wait_s':now-user['at'],
                            'answer_from_submission_s':now-user['at']+result['first_answer_line_s'] if result.get('first_answer_line_s') else None})
                        append(result)
                        with lock:counts['questions']+=1
                        if result.get('error'):raise RuntimeError(str(result))
                        if time.perf_counter()-last_progress>=30:
                            print(json.dumps({'endurance_elapsed_s':round(time.perf_counter()-start),'vlm':name,'observer':embed_config['device'],**counts}),flush=True)
                            last_progress=time.perf_counter()
                    if worker_errors:raise RuntimeError('; '.join(worker_errors))
                finally:
                    stop.set();capture_worker.join(timeout=5);observer.join(timeout=130)
                    with lock:buffer_bytes=sum(len(f['bytes']) for f in buffer);undelivered=len(pending)
                    manifest={'status':'completed' if time.perf_counter()-start>=args.seconds and not worker_errors else 'incomplete',
                        'model':name,'observer_model':'EmbeddingGemma 2 GGUF','observer_device':embed_config['device'],
                        'duration_target_s':args.seconds,'elapsed_s':time.perf_counter()-start,'counters':counts,
                        'buffer_frames':len(buffer),'buffer_bytes':buffer_bytes,'undelivered_at_end':undelivered,'worker_errors':worker_errors,
                        'scope':'Synthetic 2 Hz screen playback. One-second embedding observation and event/vector recording in alternating five-minute blocks. E4B answers submitted questions only.'}
                    (folder/'manifest.json').write_text(json.dumps(manifest,indent=2),encoding='utf-8')
        finally:
            stop.set()
            if embed_process and embed_process.poll() is None:
                embed_process.terminate()
                try:embed_process.wait(timeout=15)
                except subprocess.TimeoutExpired:embed_process.kill();embed_process.wait()
            if embed_log:embed_log.close()

if __name__=='__main__':main()
