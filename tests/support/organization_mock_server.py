#!/usr/bin/env python3
"""Loopback-only deterministic organization provider. No real credentials or billing."""
import argparse,json,time,threading
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
parser=argparse.ArgumentParser();parser.add_argument('--port',type=int,required=True);args=parser.parse_args()
class Handler(BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  size=int(self.headers.get('content-length','0'));request=json.loads(self.rfile.read(size));body=json.dumps({'tags':['整理/Rust'],'summary':'A deterministic note summary.'},ensure_ascii=False)
  if any('invalid-fixture' in str(m.get('content','')) for m in request.get('messages',[])):body='not JSON'
  events=[{'choices':[{'delta':{'content':body},'finish_reason':None}]},{'choices':[{'delta':{},'finish_reason':'stop'}]}]
  response=''.join('data: '+json.dumps(e,ensure_ascii=False)+'\n\n' for e in events)+'data: [DONE]\n\n';data=response.encode()
  self.send_response(200);self.send_header('Content-Type','text/event-stream');self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
ThreadingHTTPServer(('127.0.0.1',args.port),Handler).serve_forever()
