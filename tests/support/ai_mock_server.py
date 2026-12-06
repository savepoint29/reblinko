#!/usr/bin/env python3
"""Local protocol fixture for P6 browser tests; never calls a model vendor."""
import json,time
from http.server import ThreadingHTTPServer,BaseHTTPRequestHandler
from pathlib import Path
class Provider(BaseHTTPRequestHandler):
 protocol_version='HTTP/1.1'
 def log_message(self,*args):pass
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  with open(str(log_dir / 'requests.jsonl'),'a') as out:out.write(json.dumps(body)+'\n')
  source=body['messages'][-1]['content']
  if body.get('model') == 'p64-test-slow':source='slow request'
  if body.get('model') == 'p64-test-fail':source='fail request'
  if 'fail request' in source:
   self.send_response(429);self.send_header('Content-Length','0');self.send_header('Retry-After','1');self.end_headers();return
  text='Partial response' if 'slow request' in source else 'Summary of source text' if body['messages'][0]['role']=='system' and body['messages'][0]['content'].startswith('Summarize') else 'Edited writing text' if body['messages'][0]['role']=='system' else 'Hello from AI'
  self.send_response(200);self.send_header('Content-Type','text/event-stream');self.send_header('Transfer-Encoding','chunked');self.end_headers()
  def emit(value):
   data=('data: '+value+'\n\n').encode();self.wfile.write(f'{len(data):x}\r\n'.encode()+data+b'\r\n');self.wfile.flush()
  try:
   emit(json.dumps({'choices':[{'delta':{'reasoning_content':'Thinking briefly'}}]}));emit(json.dumps({'choices':[{'delta':{'content':text}}]}))
   if 'slow request' in source:
    self.connection.settimeout(12)
    try:closed=not self.connection.recv(1)
    except (ConnectionResetError,BrokenPipeError):closed=True
    except TimeoutError:closed=False
    with open(str(log_dir / 'cancelled.jsonl'),'a') as out:out.write(json.dumps({'closed':closed,'source':source})+'\n')
    self.close_connection=True;return
   if 'truncated request' in source:self.close_connection=True;return
   time.sleep(.12)
   emit(json.dumps({'choices':[{'delta':{},'finish_reason':'stop'}]}));emit(json.dumps({'choices':[],'usage':{'prompt_tokens':3,'completion_tokens':2,'total_tokens':5}}));emit('[DONE]');self.wfile.write(b'0\r\n\r\n');self.wfile.flush()
  except (BrokenPipeError,ConnectionResetError):self.close_connection=True

if __name__ == '__main__':
 import argparse
 parser=argparse.ArgumentParser()
 parser.add_argument('--port',type=int,default=19063)
 parser.add_argument('--host',default='127.0.0.1')
 parser.add_argument('--log-dir',type=Path,default=Path('/tmp/blinko-ai-mock'))
 options=parser.parse_args();log_dir=options.log_dir;log_dir.mkdir(parents=True,exist_ok=True)
 server=ThreadingHTTPServer((options.host,options.port),Provider)
 print(f'AI mock listening on http://127.0.0.1:{server.server_port}/v1',flush=True)
 try:server.serve_forever()
 except KeyboardInterrupt:server.server_close()
