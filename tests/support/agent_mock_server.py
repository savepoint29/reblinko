#!/usr/bin/env python3
"""Loopback Agent model + stateless MCP fixture. Synthetic credentials only."""
import argparse,json,pathlib,re,select,socket,threading,time
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
p=argparse.ArgumentParser();p.add_argument('--port',type=int,required=True);p.add_argument('--log-dir',required=True);args=p.parse_args();folder=pathlib.Path(args.log_dir);folder.mkdir(parents=True,exist_ok=True)
lock=threading.Lock();state={'models':[],'calls':[],'closed':0}
def record(kind,value):
 with lock:
  state[kind].append(value)
  with (folder/(kind+'.jsonl')).open('a') as output:output.write(json.dumps(value)+'\n')
class Handler(BaseHTTPRequestHandler):
 def log_message(self,*args):pass
 def reply(self,value,status=200):
  data=json.dumps(value).encode();self.send_response(status);self.send_header('content-type','application/json');self.send_header('content-length',str(len(data)));self.end_headers();self.wfile.write(data)
 def event(self,value):return 'data: '+json.dumps(value,ensure_ascii=False)+'\n\n'
 def wait_closed(self):
  deadline=time.monotonic()+30
  while time.monotonic()<deadline:
   ready,_,_=select.select([self.connection],[],[],.1)
   if ready:
    try:closed=not self.connection.recv(1,socket.MSG_PEEK)
    except OSError:closed=True
    if closed:
     with lock:state['closed']+=1
     return
 def do_GET(self):
  if self.path=='/stats':
   with lock:result={k:list(v) if isinstance(v,list) else v for k,v in state.items()}
   return self.reply(result)
  self.reply({},404)
 def do_DELETE(self):self.reply({})
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers.get('content-length','0'))) or '{}')
  if self.path.rstrip('/')=='/mcp':
   method=body.get('method')
   if method=='notifications/initialized':return self.reply({},202)
   if method=='initialize':result={'protocolVersion':'2025-06-18','capabilities':{'tools':{}},'serverInfo':{'name':'agent-browser-fixture','version':'1'}}
   elif method=='tools/list':result={'tools':[{'name':'echo','description':'Loopback fixture echo','inputSchema':{'type':'object','properties':{'text':{'type':'string'}},'additionalProperties':False},'annotations':{'readOnlyHint':True}}]}
   elif method=='tools/call':
    record('calls',{'path':self.path,'name':body['params']['name'],'arguments':body['params']['arguments'],'authorized':self.headers.get('authorization')=='Bearer agent-mcp-secret-key'})
    if body['params']['arguments'].get('text')=='slow':self.wait_closed();return
    result={'content':[{'type':'text','text':'Loopback remote result'}],'isError':False}
   else:return self.reply({},400)
   return self.reply({'jsonrpc':'2.0','id':body.get('id'),'result':result})
  if self.path!='/v1/chat/completions':return self.reply({},404)
  record('models',{'model':body.get('model'),'messages':body.get('messages'),'tools':body.get('tools'),'authorized':self.headers.get('authorization')=='Bearer agent-model-secret-key'})
  messages=body['messages'];last=max(i for i,m in enumerate(messages) if m['role']=='user');prompt=messages[last]['content'];results=[m for m in messages[last+1:] if m['role']=='tool']
  if results:
   content='Range review complete.' if 'insight-summary' in prompt else 'Exact statistics ready.' if 'insight-stats' in prompt else 'Clarification received.' if 'insight-ask' in prompt else 'Request declined.' if 'declined' in results[-1]['content'] else 'Tool could not complete.' if 'failed' in results[-1]['content'] or 'could not be prepared' in results[-1]['content'] else 'Found your notebook.' if 'agent-read' in prompt else 'Agent fixture complete.'
   delta={'content':content};finish='stop'
  else:
   if 'insight-ask' in prompt:name='interaction_ask_user';arguments={'question':'Which year should I review?','options':['2024','2025']}
   elif 'insight-summary' in prompt or 'insight-stats' in prompt:
    name='notes_stats' if 'insight-stats' in prompt else 'notes_summarize_range';year='2022' if 'overflow' in prompt else '2020' if 'empty' in prompt else '2024';arguments={'date_from':year+'-01-01','date_to':year+'-12-31','timezone':'UTC'}
   elif 'agent-create' in prompt:name='notes_create';arguments={'content':'Agent created fixture note #agent'}
   elif 'agent-edit' in prompt:name='notes_update_content';arguments={'note_id':int(re.search(r'agent-edit\s+(\d+)',prompt).group(1)),'content':'Agent edited fixture note'}
   elif 'agent-mcp' in prompt:
    name=next(t['function']['name'] for t in body['tools'] if t['function']['name'].startswith('remote_'));arguments={'text':'slow' if 'slow' in prompt else 'MCP fixture marker'}
   else:name='notes_search';arguments={'query':'AI notebook'}
   delta={'reasoning_content':'Fixture tool plan','tool_calls':[{'index':0,'id':'fixture-call','type':'function','function':{'name':name,'arguments':json.dumps(arguments)}}]};finish='tool_calls'
  wire=(self.event({'choices':[{'index':0,'delta':delta,'finish_reason':finish}]})+self.event({'choices':[],'usage':{'prompt_tokens':10,'completion_tokens':4,'total_tokens':14}})+'data: [DONE]\n\n').encode()
  self.send_response(200);self.send_header('content-type','text/event-stream');self.send_header('content-length',str(len(wire)));self.end_headers();self.wfile.write(wire)
ThreadingHTTPServer(('127.0.0.1',args.port),Handler).serve_forever()
