"""Check Korean queries against saved GPU image vectors, using CPU text embeddings."""
import json
import subprocess
import time
import benchmark as b
from coexistence import embedding

def main():
    folder=b.ART/'korean-retrieval';folder.mkdir(exist_ok=True)
    source=b.ART/'embedding/gpu/vectors.json'
    if not source.exists():raise RuntimeError('GPU image vectors are required')
    image_vectors=json.loads(source.read_text(encoding='utf-8'))['images']
    argv=[str(next((b.ART/'runtime/cuda').rglob('llama-server.exe'))),'-m',str(b.ART/'embedding-model/google-embeddinggemma-2-q8_0.gguf'),
        '--embeddings','--pooling','mean','--no-mmproj','--device','none','-ngl','0','-c','2048','-b','2048','-ub','2048','-np','1',
        '--host','127.0.0.1','--port','9933','--alias','embeddinggemma2','--fit','off','-t','6','--poll','0']
    log=(folder/'server.log').open('w',encoding='utf-8');process=subprocess.Popen(argv,stdout=log,stderr=subprocess.STDOUT,creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        for _ in range(90):
            if process.poll() is not None:raise RuntimeError('CPU text embedder exited')
            try:
                if b.json_get('http://127.0.0.1:9933','/health')['status']=='ok':break
            except Exception:pass
            time.sleep(1)
        else:raise TimeoutError('CPU text embedder startup timeout')
        labels=['파일 저장 오류 코드가 표시된 프로그램 대화상자.','월별 판매 수량을 보여주는 표.',
                '파란색 원 여러 개와 색깔 있는 사각형들이 표시된 화면.','움직임 관찰 화면에 파란색 원 한 개가 보임.']
        vectors,elapsed=embedding.embed('http://127.0.0.1:9933',['task: search result | query: '+x for x in labels])
        results=[];queries=[]
        categories=['ui','table','objects','temporal']
        for case,image in zip(b.cases(),image_vectors):
            scores=[embedding.similarity(image,v) for v in vectors]
            guess=categories[max(range(4),key=lambda i:scores[i])]
            results.append({'case':case['id'],'expected_category':case['category'],'classification':guess,'classification_correct':guess==case['category'],'scores':scores})
            if case['category']=='ui':q=f"오류 코드 {case['answer']}가 표시된 파일 저장 오류 화면."
            elif case['category']=='table':q=f"2월 판매 수량이 {case['answer']}인 월별 판매 표."
            elif case['category']=='objects':q=f"파란색 원이 {case['answer']}개 보이는 화면."
            else:q='파란색 원 한 개가 있는 움직임 관찰 화면.'
            queries.append('task: search result | query: '+q)
        query_vectors,query_s=embedding.embed('http://127.0.0.1:9933',queries)
        for i,(query,record) in enumerate(zip(query_vectors,results)):
            ranked=sorted(range(len(image_vectors)),key=lambda j:-embedding.similarity(query,image_vectors[j]))
            record['retrieved']=[b.cases()[j]['id'] for j in ranked[:3]]
            record['retrieval_top1']=ranked[0]==i if record['expected_category']!='temporal' else None
            record['retrieval_top3']=i in ranked[:3] if record['expected_category']!='temporal' else None
        (folder/'result.json').write_text(json.dumps({'image_vectors':'saved GPU vectors','text_backend':'CPU','labels_s':elapsed,'query_batch_s':query_s,'argv':argv,'tests':results},ensure_ascii=False,indent=2),encoding='utf-8')
        eligible=[r for r in results if r['retrieval_top1'] is not None]
        print('Korean classification',sum(r['classification_correct'] for r in results),len(results),'retrieval',sum(r['retrieval_top1'] for r in eligible),len(eligible))
    finally:
        if process.poll() is None:
            process.terminate()
            try:process.wait(timeout=10)
            except subprocess.TimeoutExpired:process.kill();process.wait()
        log.close()

if __name__=='__main__':main()
