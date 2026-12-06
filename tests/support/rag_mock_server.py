#!/usr/bin/env python3
"""Deterministic P7 embedding fixture, with the P6 chat protocol fixture."""
import importlib.util, json
from pathlib import Path
from http.server import ThreadingHTTPServer
spec=importlib.util.spec_from_file_location('chat',Path(__file__).with_name('ai_mock_server.py'))
chat=importlib.util.module_from_spec(spec);spec.loader.exec_module(chat)
class Provider(chat.Provider):
 def do_POST(self):
  if not self.path.endswith('/embeddings'):return super().do_POST()
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  with open(str(chat.log_dir/'embeddings.jsonl'),'a') as out:out.write(json.dumps({'model':body['model'],'count':len(body['input'])})+'\n')
  if body['model']=='p7-fail' and not (chat.log_dir/'recover').exists():self.send_response(429);self.send_header('Content-Length','0');self.end_headers();return
  data=[]
  for i,text in enumerate(body['input']):
   v=[0.0]*body['dimensions'];v[0]=1.0
   if len(v)>1:v[1]=0.25 if 'private' in text.lower() else 0.0
   data.append({'index':i,'embedding':v})
  payload=json.dumps({'model':body['model'],'data':data}).encode()
  self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(payload)));self.end_headers();self.wfile.write(payload)
if __name__=='__main__':
 import argparse
 p=argparse.ArgumentParser();p.add_argument('--host',default='127.0.0.1');p.add_argument('--port',type=int,default=19067);p.add_argument('--log-dir',type=Path,default=Path('/tmp/blinko-p7-mock'));o=p.parse_args();chat.log_dir=o.log_dir;chat.log_dir.mkdir(parents=True,exist_ok=True)
 print(f'P7 fixture on 127.0.0.1:{o.port}',flush=True);ThreadingHTTPServer((o.host,o.port),Provider).serve_forever()
