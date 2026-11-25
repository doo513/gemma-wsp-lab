"""Reproducible local vision diagnostics. All inference traffic stays on loopback."""
import argparse
import base64
import ctypes
from ctypes import wintypes
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import threading
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parent
ART = ROOT / 'artifacts'
FIX = ART / 'fixtures'
HUB = Path.home() / '.cache/huggingface/hub'
MODEL_FILES = {
    'google-e4b': ('models--google--gemma-4-E4B-it-qat-q4_0-gguf', 'gemma-4-E4B_q4_0-it.gguf', 'gemma-4-E4B-it-mmproj.gguf'),
    'unsloth-e4b': ('models--unsloth--gemma-4-E4B-it-GGUF', 'gemma-4-E4B-it-Q4_K_M.gguf', 'mmproj-BF16.gguf'),
    'unsloth-e2b': ('models--unsloth--gemma-4-E2B-it-GGUF', 'gemma-4-E2B-it-Q4_K_M.gguf', 'mmproj-BF16.gguf'),
}

def json_get(base, path):
    with urllib.request.urlopen(base + path, timeout=5) as response:
        return json.load(response)

def file_hash(path):
    with path.open('rb') as source:
        return hashlib.file_digest(source, 'sha256').hexdigest()

def resolve_model(name):
    repo, model, projector = MODEL_FILES[name]
    candidates = sorted((HUB / repo / 'snapshots').glob('*/' + model))
    if len(candidates) != 1:
        raise RuntimeError(f'Expected one pinned snapshot for {name}, found {len(candidates)}')
    path = candidates[0]
    project = path.parent / projector
    if not project.is_file():
        raise RuntimeError('Missing matching projector')
    return path, project

def data_url(path):
    return 'data:image/png;base64,' + base64.b64encode(path.read_bytes()).decode('ascii')

def selected_frames(case, count):
    indices = {1: [5], 3: [0, 2, 5], 6: [0, 1, 2, 3, 4, 5]}[count]
    return [FIX / case['frames'][i] for i in indices]

def parse_answer(content):
    match = re.search(r'(?:^|\n)\s*(?:정답|답)\s*[:：]\s*([^\r\n]+)', content)
    if not match:
        return None
    return re.sub(r'[\s\"\'`*.,。]+', '', match.group(1)).strip()

def stream_chat(base, model, frames, question, cache=True, max_tokens=128):
    content = []
    for index, path in enumerate(frames):
        content.extend([{'type': 'text', 'text': f'Image {index+1}, chronological order.'},
                        {'type': 'image_url', 'image_url': {'url': data_url(path)}}])
    content.append({'type': 'text', 'text': question})
    payload = {'model': model, 'stream': True, 'stream_options': {'include_usage': True},
               'temperature': 0, 'seed': 42, 'max_tokens': max_tokens,
               'cache_prompt': cache, 'timings_per_token': True,
               'chat_template_kwargs': {'enable_thinking': False},
               'messages': [
                   {'role': 'system', 'content': '제공된 이미지와 질문만 근거로 답하세요. 첫 줄은 반드시 "답: 값" 형식이며 값 뒤에 다른 말을 붙이지 마세요. 둘째 줄에 근거를 한 문장으로 쓰세요. 관찰할 수 없는 내용은 판단불가라고 답하세요.'},
                   {'role': 'user', 'content': content}]}
    encoded = json.dumps(payload, ensure_ascii=False).encode('utf-8')
    request = urllib.request.Request(base + '/v1/chat/completions', data=encoded, headers={'Content-Type': 'application/json'})
    start = time.perf_counter()
    result = {'content': '', 'reasoning': '', 'first_token_s': None, 'first_content_s': None,
              'first_answer_line_s': None, 'finish_reason': None, 'usage': {}, 'timings': {}, 'request_bytes': len(encoded)}
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            for line in response:
                if not line.startswith(b'data: '):
                    continue
                value = line[6:].strip()
                if value == b'[DONE]':
                    break
                chunk = json.loads(value)
                elapsed = time.perf_counter() - start
                if chunk.get('usage'):
                    result['usage'] = chunk['usage']
                if chunk.get('timings'):
                    result['timings'] = chunk['timings']
                for choice in chunk.get('choices', []):
                    delta = choice.get('delta', {})
                    text = delta.get('content') or ''
                    thought = delta.get('reasoning_content') or ''
                    if (text or thought) and result['first_token_s'] is None:
                        result['first_token_s'] = elapsed
                    if text.strip() and result['first_content_s'] is None:
                        result['first_content_s'] = elapsed
                    result['content'] += text
                    result['reasoning'] += thought
                    if result['first_answer_line_s'] is None and re.search(r'(?:정답|답)\s*[:：][^\n]+\n', result['content']):
                        result['first_answer_line_s'] = elapsed
                    if choice.get('finish_reason'):
                        result['finish_reason'] = choice['finish_reason']
        result['total_s'] = time.perf_counter() - start
        if result['first_answer_line_s'] is None and parse_answer(result['content']) is not None:
            result['first_answer_line_s'] = result['total_s']
        result['answer'] = parse_answer(result['content'])
    except Exception as error:
        result['total_s'] = time.perf_counter() - start
        result['error'] = str(error)
        if isinstance(error, urllib.error.HTTPError):
            result['error_body'] = error.read(3000).decode('utf-8', errors='replace')
    return result

class MemoryCounters(ctypes.Structure):
    _fields_ = [('cb', wintypes.DWORD), ('PageFaultCount', wintypes.DWORD)] + [
        (name, ctypes.c_size_t) for name in ['PeakWorkingSetSize', 'WorkingSetSize', 'QuotaPeakPagedPoolUsage',
        'QuotaPagedPoolUsage', 'QuotaPeakNonPagedPoolUsage', 'QuotaNonPagedPoolUsage', 'PagefileUsage',
        'PeakPagefileUsage', 'PrivateUsage']]

def process_memory(pid):
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    psapi = ctypes.WinDLL('psapi')
    psapi.GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.POINTER(MemoryCounters), wintypes.DWORD]
    handle = kernel.OpenProcess(0x410, False, pid)
    if not handle:
        return {}
    try:
        counters = MemoryCounters()
        counters.cb = ctypes.sizeof(counters)
        if psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
            return {'private_mib': counters.PrivateUsage / 2**20, 'working_set_mib': counters.WorkingSetSize / 2**20}
        return {}
    finally:
        kernel.CloseHandle(handle)

class Monitor:
    def __init__(self, pid, output):
        self.pid, self.output = pid, output
        self.stop_event = threading.Event()
        self.thread = threading.Thread(target=self.loop, daemon=True)
    def loop(self):
        with self.output.open('a', encoding='utf-8') as stream:
            while not self.stop_event.is_set():
                row = {'utc': datetime.now(timezone.utc).isoformat(), **process_memory(self.pid)}
                try:
                    line = subprocess.check_output(['nvidia-smi', '--query-gpu=memory.used,utilization.gpu,temperature.gpu,power.draw', '--format=csv,noheader,nounits'], text=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW).strip().splitlines()[0]
                    values = line.split(',')
                    for key, value in zip(['gpu_board_used_mib', 'gpu_util_percent', 'gpu_temp_c', 'gpu_power_w'], values):
                        try: row[key] = float(value.strip())
                        except ValueError: row[key] = None
                except Exception as error: row['monitor_error'] = str(error)
                stream.write(json.dumps(row) + '\n'); stream.flush()
                self.stop_event.wait(1)
    def __enter__(self):
        self.thread.start(); return self
    def __exit__(self, *_):
        self.stop_event.set(); self.thread.join(timeout=7)

class Server:
    def __init__(self, name, directory, context=4096, image_tokens=280):
        self.name, self.directory = name, directory
        self.model, self.projector = resolve_model(name)
        self.base = 'http://127.0.0.1:9932'
        runtime = list((ART / 'runtime/cuda').rglob('llama-server.exe'))
        if len(runtime) != 1: raise RuntimeError('Prepare exactly one CUDA server binary first')
        self.argv = [str(runtime[0]), '-m', str(self.model), '--mmproj', str(self.projector),
            '--host', '127.0.0.1', '--port', '9932', '--alias', name, '-c', str(context), '-np', '1',
            '-ngl', '999', '-fa', 'on', '-ctk', 'q8_0', '-ctv', 'q8_0', '--fit', 'off',
            '--image-min-tokens', str(image_tokens), '--image-max-tokens', str(image_tokens),
            '--reasoning-budget', '0', '--reasoning-format', 'none', '--jinja', '-t', '6', '-tb', '6', '--poll', '0']
    def __enter__(self):
        self.directory.mkdir(parents=True, exist_ok=True)
        self.log = (self.directory / 'server.log').open('w', encoding='utf-8')
        self.started = time.perf_counter()
        self.process = subprocess.Popen(self.argv, stdout=self.log, stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            for _ in range(180):
                if self.process.poll() is not None: raise RuntimeError('Server exited; inspect server.log')
                try:
                    if json_get(self.base, '/health').get('status') == 'ok': break
                except Exception: pass
                time.sleep(1)
            else: raise TimeoutError('Model readiness exceeded 180 seconds')
            self.load_s = time.perf_counter() - self.started
            props = json_get(self.base, '/props')
            (self.directory / 'configuration.json').write_text(json.dumps({'name': self.name, 'argv': self.argv, 'load_s': self.load_s,
                'model': {'path': str(self.model), 'bytes': self.model.stat().st_size, 'sha256': file_hash(self.model)},
                'projector': {'path': str(self.projector), 'bytes': self.projector.stat().st_size, 'sha256': file_hash(self.projector)},
                'slots': props.get('total_slots'), 'context': props.get('default_generation_settings', {}).get('n_ctx'),
                'version': subprocess.check_output([self.argv[0], '--version'], text=True, stderr=subprocess.STDOUT)}, ensure_ascii=False, indent=2), encoding='utf-8')
            return self
        except BaseException:
            self.__exit__(); raise
    def __exit__(self, *_):
        if self.process.poll() is None:
            self.process.terminate()
            try: self.process.wait(timeout=15)
            except subprocess.TimeoutExpired: self.process.kill(); self.process.wait(timeout=10)
        self.log.close()

def cases():
    return json.loads((FIX / 'cases.json').read_text(encoding='utf-8'))['cases']

def run_comparison(args):
    directory = ART / args.run
    directory.mkdir(parents=True, exist_ok=True)
    all_cases = cases()[:args.cases]
    records_file = directory / 'requests.jsonl'
    completed = set()
    if records_file.exists():
        for line in records_file.read_text(encoding='utf-8').splitlines():
            r = json.loads(line)
            completed.add((r['model'], r['repeat'], r['case'], r['frame_count']))
    for model_index, name in enumerate(args.models):
        server_dir = directory / name / f'round-{args.repeat_offset}'
        with Server(name, server_dir, args.context, args.image_tokens) as server, Monitor(server.process.pid, server_dir / 'resources.jsonl'):
            warmup = stream_chat(server.base, name, selected_frames(all_cases[0], 1), all_cases[0]['question'], False)
            (server_dir / 'cold-request.json').write_text(json.dumps(warmup, ensure_ascii=False, indent=2), encoding='utf-8')
            if warmup.get('error'): raise RuntimeError('Warmup failed: ' + str(warmup))
            with records_file.open('a', encoding='utf-8') as out:
                for repeat in range(args.repeat_offset, args.repeat_offset + args.repeats):
                    ordered = all_cases if (repeat + model_index) % 2 == 0 else list(reversed(all_cases))
                    for case in ordered:
                        for count in args.frames:
                            key = (name, repeat, case['id'], count)
                            if key in completed: continue
                            result = stream_chat(server.base, name, selected_frames(case, count), case['question'], False)
                            expected = case['single_frame_answer'] if count == 1 else case['answer']
                            result.update({'model': name, 'repeat': repeat, 'case': case['id'], 'category': case['category'],
                                'frame_count': count, 'expected': expected, 'correct': result.get('answer') == expected,
                                'cache_prompt': False, 'utc': datetime.now(timezone.utc).isoformat()})
                            out.write(json.dumps(result, ensure_ascii=False) + '\n'); out.flush()
                            print(json.dumps({'model': name, 'repeat': repeat, 'case': case['id'], 'frames': count,
                                'seconds': round(result['total_s'], 3), 'answer': result.get('answer'), 'correct': result['correct'],
                                'error': result.get('error')}, ensure_ascii=False), flush=True)
                            if result.get('error'): raise RuntimeError('Request failed; stopped to preserve reproducibility')
            # Explicitly separate exact-prefix reuse from the main no-reuse comparison.
            cache_rows = []
            for i in range(6):
                cache_rows.append({'iteration': i, **stream_chat(server.base, name, selected_frames(all_cases[0], 1), all_cases[0]['question'], True)})
            (server_dir / 'cache-reuse.json').write_text(json.dumps(cache_rows, ensure_ascii=False, indent=2), encoding='utf-8')

def percentile(values, fraction):
    ordered = sorted(values)
    return ordered[max(0, math.ceil(len(ordered) * fraction) - 1)] if ordered else None

def summarize(run):
    directory = ART / run
    rows = [json.loads(line) for line in (directory / 'requests.jsonl').read_text(encoding='utf-8').splitlines()]
    summary = []
    for name in sorted({r['model'] for r in rows}):
        for count in sorted({r['frame_count'] for r in rows}):
            subset = [r for r in rows if r['model'] == name and r['frame_count'] == count]
            item = {'model': name, 'frames': count, 'n': len(subset), 'correct': sum(r['correct'] for r in subset),
                    'errors': sum('error' in r for r in subset), 'truncated': sum(r.get('finish_reason') == 'length' for r in subset)}
            for key in ['total_s', 'first_content_s', 'first_answer_line_s']:
                values = [r[key] for r in subset if r.get(key) is not None]
                item[key] = {'median': statistics.median(values) if values else None, 'p95': percentile(values, .95)}
            summary.append(item)
    (directory / 'summary.json').write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(summary, ensure_ascii=False, indent=2))

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--run', default='comparison')
    parser.add_argument('--models', nargs='+', choices=list(MODEL_FILES), default=list(MODEL_FILES))
    parser.add_argument('--frames', nargs='+', type=int, choices=[1,3,6], default=[1,3,6])
    parser.add_argument('--repeats', type=int, default=5)
    parser.add_argument('--repeat-offset', type=int, default=0)
    parser.add_argument('--cases', type=int, default=20)
    parser.add_argument('--context', type=int, default=4096)
    parser.add_argument('--image-tokens', type=int, default=280)
    parser.add_argument('--summary', action='store_true')
    args = parser.parse_args()
    if args.summary: summarize(args.run)
    else: run_comparison(args)

if __name__ == '__main__':
    main()
