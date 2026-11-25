"""Network-boundary and scoring checks without a model."""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import threading
import unittest
import benchmark as b

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_): pass
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.request = request
        self.send_response(200); self.send_header('Content-Type','text/event-stream'); self.end_headers()
        for delta in [{'role':'assistant'}, {'reasoning_content':'checking'}, {'content':'답: '}, {'content':'왼쪽\n'}, {'content':'원이 왼쪽으로 이동했습니다.'}]:
            self.wfile.write(('data: '+json.dumps({'choices':[{'delta':delta}]},ensure_ascii=False)+'\n\n').encode())
        self.wfile.write(b'data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"completion_tokens":12}}\n\ndata: [DONE]\n\n')

class Checks(unittest.TestCase):
    def test_answer_does_not_take_number_from_explanation(self):
        self.assertIsNone(b.parse_answer('The code could be E135.'))
    def test_korean_answer(self):
        self.assertEqual(b.parse_answer('답: 왼쪽\n근거 문장'), '왼쪽')
    def test_frame_selection_keeps_temporal_endpoints(self):
        case=b.cases()[-1]
        self.assertEqual([p.name for p in b.selected_frames(case,3)],[case['frames'][i] for i in [0,2,5]])
    def test_single_frame_temporal_ground_truth(self):
        self.assertTrue(all(c['single_frame_answer']=='판단불가' for c in b.cases() if c['category']=='temporal'))
    def test_sse_and_request_contract(self):
        server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
        worker=threading.Thread(target=server.serve_forever,daemon=True); worker.start()
        try:
            result=b.stream_chat(f'http://127.0.0.1:{server.server_port}','test',b.selected_frames(b.cases()[0],1),'방향?',False)
            self.assertEqual(result['answer'],'왼쪽')
            self.assertEqual(result['reasoning'],'checking')
            self.assertEqual(result['finish_reason'],'stop')
            self.assertLessEqual(result['first_token_s'],result['first_content_s'])
            self.assertLessEqual(result['first_content_s'],result['first_answer_line_s'])
            self.assertFalse(server.request['cache_prompt'])
            self.assertEqual(server.request['max_tokens'],128)
            self.assertTrue(server.request['messages'][1]['content'][1]['image_url']['url'].startswith('data:image/png;base64,'))
        finally:
            server.shutdown(); server.server_close(); worker.join()

if __name__=='__main__': unittest.main(verbosity=2)
