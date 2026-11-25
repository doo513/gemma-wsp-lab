"""Build a report from saved measurements without additional inference."""
import json
import statistics
from pathlib import Path
import benchmark as b

def read_rows(path):
    return [json.loads(line) for line in path.read_text(encoding='utf-8').splitlines() if line.strip()]

def metric(rows,key):
    values=[r[key] for r in rows if isinstance(r.get(key),(int,float))]
    return (statistics.median(values),b.percentile(values,.95)) if values else (None,None)

def fmt(value):return 'N/A' if value is None else f'{value:.3f}'

def main():
    folder=b.ART/'comparison';rows=read_rows(folder/'requests.jsonl')
    lines=['# llama.cpp 화면 인식 비교 결과','',
      '정답이 있는 합성 화면 진단입니다. 자연 영상·영화 서사·실제 게임·네이티브 화면 캡처 성능을 검증한 결과는 아닙니다.',
      '',f'- 완료한 본 비교 요청: **{len(rows)} / 900**',
      '- 실행 환경: RTX 4060 Laptop 8GB, Windows, llama.cpp b12375 CUDA 12.4.',
      '- 공통 조건: 컨텍스트 4096, 동시 추론 1개, Q8 KV 캐시, Flash Attention, 시각 토큰 설정 280, 최대 출력 128, 추론 모드 끔.',
      '- 모델 순서를 회전해 5회 반복했습니다. 각 조건은 같은 이미지와 질문을 사용합니다.',
      '- 점수는 정규화한 `답: 값`의 정확 일치입니다. 형식 오류와 내용 오류를 아래 원본 응답에서 구분할 수 있습니다.',
      '- 최초 모델 로드·첫 이미지 요청·정확히 같은 입력의 캐시 재사용은 본 비교와 별도 기록입니다.',
      '', '## 화면 이해와 응답 지연','',
      '| 모델 | 이미지 수 | 정답/요청 | 첫 답변 줄 중앙값 | 첫 답변 줄 p95 | 전체 응답 중앙값 |',
      '| --- | ---: | ---: | ---: | ---: | ---: |']
    for name in ['google-e4b','unsloth-e4b','unsloth-e2b']:
        for count in [1,3,6]:
            sub=[r for r in rows if r['model']==name and r['frame_count']==count]
            answer=metric(sub,'first_answer_line_s');total=metric(sub,'total_s')
            lines.append(f"| {name} | {count} | {sum(r['correct'] for r in sub)}/{len(sub)} | {fmt(answer[0])}s | {fmt(answer[1])}s | {fmt(total[0])}s |")
    lines+=['','첫 답변 줄은 `답:` 뒤 첫 줄이 완성된 시점입니다. 첫 글자 출력보다 보수적인 측정이며 의미 정확성 자체를 판정하지는 않습니다.',
      '', '## 유형별 점수','', '| 모델 | 오류 코드 | 표 숫자 | 원 개수 | 이동/정보 부족 |','| --- | ---: | ---: | ---: | ---: |']
    for name in ['google-e4b','unsloth-e4b','unsloth-e2b']:
        cells=[]
        for category in ['ui','table','objects','temporal']:
            sub=[r for r in rows if r['model']==name and r['category']==category]
            cells.append(f"{sum(r['correct'] for r in sub)}/{len(sub)}")
        lines.append('| '+name+' | '+' | '.join(cells)+' |')
    lines+=['','이동 문제의 이미지 1장 조건은 `판단불가`가 정답입니다. 3장·6장 조건은 실제 이동 방향을 요구합니다.',
      '', '## 메모리','', '| 모델 | 추론 중 GPU 보드 사용 최고치 | 서버 전용 할당 최고치 | 서버 상주 RAM 최고치 |','| --- | ---: | ---: | ---: |']
    for name in ['google-e4b','unsloth-e4b','unsloth-e2b']:
        resources=[]
        for path in (folder/name).glob('round-*/resources.jsonl'):resources+=read_rows(path)
        def peak(key):return max((r.get(key) or 0 for r in resources),default=0)
        lines.append(f"| {name} | {peak('gpu_board_used_mib'):.0f} MiB | {peak('private_mib'):.0f} MiB | {peak('working_set_mib'):.0f} MiB |")
    lines+=['','GPU 수치는 모델 단독 할당량이 아닌 보드 전체 사용량입니다. 전용 할당은 상주 RAM과 다릅니다. 1초 주기 표본이며 로드 중의 순간 최고치는 포함하지 않습니다.',
      '', '## 임베딩 모델','']
    path=b.ART/'embedding/results.json'
    if path.exists():
        for result in json.loads(path.read_text(encoding='utf-8')):
            if result['status']!='passed':lines.append(f"- {result['device']}: **실패/미지원** — `{result.get('error')}`. 해당 server.log 참조.");continue
            tests=result['tests'];retrieval=[r for r in tests if r.get('retrieval_top1') is not None]
            lines.append(f"- {result['device']}: 이미지 임베딩 중앙값 {statistics.median(r['image_s'] for r in tests):.3f}s, 분류 {sum(r['classification_correct'] for r in tests)}/{len(tests)}, 검색 top-1 {sum(r['retrieval_top1'] for r in retrieval)}/{len(retrieval)}, top-3 {sum(r['retrieval_top3'] for r in retrieval)}/{len(retrieval)}.")
        lines.append('- 이 검사는 벡터 유사도 분류·검색입니다. Google Decision Maker의 보정된 확률·판단 품질, 자유 설명 능력, 인물 추적을 검증하지 않습니다.')
    else:lines.append('- 아직 실행하지 않았습니다.')
    korean_path=b.ART/'korean-retrieval/result.json'
    if korean_path.exists():
        korean=json.loads(korean_path.read_text(encoding='utf-8'));tests=korean['tests'];eligible=[r for r in tests if r.get('retrieval_top1') is not None]
        lines+=['','## 한국어 질의 추가 확인','',
            f"- 동일한 저장 이미지 벡터에 한국어 분류 후보를 사용한 결과: {sum(r['classification_correct'] for r in tests)}/{len(tests)}.",
            f"- 한국어 검색: top-1 {sum(r['retrieval_top1'] for r in eligible)}/{len(eligible)}, top-3 {sum(r['retrieval_top3'] for r in eligible)}/{len(eligible)}.",
            '- 이미지 벡터는 GPU에서 저장한 것을 재사용했고, 한국어 텍스트 임베딩은 CPU에서 계산했습니다.',
            '- 같은 합성 화면에 대한 언어별 진단입니다. 독립 검증 집합의 성능이나 모든 한국어 화면에 대한 정확도로 일반화하지 않습니다.',
            '- 30분 지속 시험은 원래 영어 분류 후보와 보류 규칙을 유지했습니다. 한국어 후보의 점수로 그 결과를 바꾸지 않았습니다.']
    path=b.ART/'coexistence/result.json'
    if path.exists():
        data=json.loads(path.read_text(encoding='utf-8'));lines+=['','## 임베딩 동시 실행','']
        if isinstance(data,dict):lines.append('- '+data.get('reason',''))
        else:
            for result in data:
                med,p95=metric(result['requests'],'first_answer_line_s')
                lines.append(f"- {result['mode']}: {result['status']}, E4B 첫 답변 줄 중앙값 {fmt(med)}s / p95 {fmt(p95)}s, 배경 이미지 임베딩 {len(result['background'])}회.")
    path=b.ART/'endurance/requests.jsonl'
    if path.exists():
        endurance=read_rows(path);manifest=json.loads((b.ART/'endurance/manifest.json').read_text(encoding='utf-8')) if (b.ART/'endurance/manifest.json').exists() else {}
        lines+=['','## 30분 지속 부하','',f"- 실제 경과: {manifest.get('elapsed_s','진행 중')}초. 선택 모델: {manifest.get('model','진행 중')}.",
            '- 고정된 합성 시퀀스를 실시간 재생하고 15초마다 질문합니다. 5분 단위로 임베딩 관찰을 끄고 켜서 비교합니다.',
            '- 관찰·분류·벡터 기록은 임베딩 모델이 수행하고, E4B는 질문에만 답합니다. 꺼짐 구간에도 임베딩 모델은 로드된 상태입니다.',
            '', '| 관찰 | 질문 수 | 첫 답변 줄까지 중앙값 | p95 | 정답 |','| --- | ---: | ---: | ---: | ---: |']
        for on in [False,True]:
            sub=[r for r in endurance if r['kind']=='question' and r['observation_on']==on];med,p95=metric(sub,'answer_from_submission_s')
            lines.append(f"| {'켜짐' if on else '꺼짐'} | {len(sub)} | {fmt(med)}s | {fmt(p95)}s | {sum(r['correct'] for r in sub)}/{len(sub)} |")
        questions=[r for r in endurance if r['kind']=='question']
        pairs=[]
        for key in sorted({(r['case'],r['step']) for r in questions}):
            groups=[[r['answer_from_submission_s'] for r in questions if (r['case'],r['step'])==key and r['observation_on']==on and r.get('answer_from_submission_s') is not None] for on in [False,True]]
            if all(groups):pairs.append(statistics.median(groups[1])-statistics.median(groups[0]))
        lines.append('- 켜짐/꺼짐 구간의 문항 구성과 실행 순서가 다르므로 위 전체 중앙값 차이를 관찰 오버헤드로 단정하지 않습니다.')
        if pairs:lines.append(f'- 동일 화면·프레임 {len(pairs)}개 그룹의 중앙값 차이(켜짐−꺼짐)를 동일 가중 평균한 값: {statistics.mean(pairs):+.3f}s. 무작위 교차 실험의 인과 추정치는 아닙니다.')
        obs=[r for r in endurance if r['kind']=='observation'];med,p95=metric(obs,'evidence_age_at_completion_s')
        lines+=[f"",f"- 관찰 결과가 완료될 때 근거 프레임의 나이: 중앙값 {fmt(med)}s / p95 {fmt(p95)}s.",f"- 캡처·버퍼 집계: `{json.dumps(manifest.get('counters',{}),ensure_ascii=False)}`"]
        lines.append(f"- 임베딩 관찰 분류: {sum(r.get('correct',False) for r in obs)}/{len(obs)}, 판단 보류 {sum(r.get('abstained',False) for r in obs)}건. 보류는 정답으로 세지 않습니다.")
        lines.append(f"- 관찰 모델 실행 장치: {manifest.get('observer_device','진행 중')}. 시간·분류·이미지 참조·벡터 기록은 `endurance/visual-memory.jsonl`에 저장합니다.")
        resource=read_rows(b.ART/'endurance/resources.jsonl')
        for key in ['private_mib','working_set_mib','gpu_board_used_mib']:
            a=[r[key] for r in resource[:60] if r.get(key) is not None];z=[r[key] for r in resource[-60:] if r.get(key) is not None]
            if a and z:lines.append(f'- {key}: 첫 60표본 중앙값 {statistics.median(a):.0f} MiB → 마지막 60표본 {statistics.median(z):.0f} MiB.')
    lines+=['','## 선택 제안','',
        '- 상시 이미지 분류·기록·검색은 EmbeddingGemma 2 GGUF의 GPU 경로를 다음 실험 기준으로 채택합니다. CPU 이미지 경로는 이번 설정에서 1 Hz 목표를 충족하지 못했습니다.',
        '- 상세 화면 질문과 대화 모델은 기존 Unsloth E4B Q4_K_M을 유지합니다. Google QAT도 이 진단에서 정확도가 같고 속도가 유사했으며 메모리 사용은 조금 낮았습니다.',
        '- E2B는 더 빠르고 메모리가 적게 들지만, 여러 이미지에서 표 숫자·개수·방향 오류가 많아 상세 해석의 기본 모델로 바꾸지 않습니다.',
        '- 분류 후보의 언어와 표현은 결과에 영향을 주었습니다. 한국어 후보를 별도 화면 검증 집합에서 확인한 뒤 실제 관찰 정책에 적용해야 합니다.',
        '- GPU와 RAM에 무조건 여유가 있다는 결과는 아닙니다. 전체 PC의 여유 RAM이 약 1.5 GiB인 시점도 있었으며 게임 동시 실행은 미검증입니다.',
        '', '## 오류·한계','',f"- HTTP/실행 오류: {sum('error' in r for r in rows)}. 출력 길이 한도 도달: {sum(r.get('finish_reason')=='length' for r in rows)}.",
        '- 동일한 합성 문항의 반복은 통계적 독립 표본이 아닙니다. 임의의 게임·자막·작은 글씨·영화 이해에 일반화하지 않습니다.',
        '- 임베딩 단독 검사는 영어 후보, 추가 언어 검사는 한국어 후보를 사용했습니다. 두 결과는 분리해 보고합니다.',
        '- 최초 Vulkan 서버의 1회 확인 결과는 컨텍스트·백엔드가 달라 CUDA 정식 비교의 속도 향상 비율로 사용하지 않습니다.',
        '- SSE 시간에는 HTTP 대기·추론·응답 수신이 포함됩니다. 이미지 전처리·시각 인코더·프롬프트 처리 시간을 완전히 분리하지 못했습니다.',
        '- 원본 응답: `comparison/requests.jsonl`. 실행 설정·해시·캐시 실험·메모리: `comparison/<model>/round-*/`.',
        '- 임베딩 로그: `embedding/`. 동시 실행: `coexistence/`. 지속 실행: `endurance/`.',
        '', '## 대표 오답','']
    seen=set()
    for r in rows:
        key=(r['model'],r['case'],r['frame_count'],r.get('answer'))
        if not r['correct'] and key not in seen:
            seen.add(key);lines.append(f"- {r['model']} / {r['case']} / {r['frame_count']}장: 정답 `{r['expected']}`, 출력 `{r.get('answer')}`.")
            if len(seen)>=20:break
    (b.ART/'REPORT.ko.md').write_text('\n'.join(lines)+'\n',encoding='utf-8')
    print(b.ART/'REPORT.ko.md')

if __name__=='__main__':main()
