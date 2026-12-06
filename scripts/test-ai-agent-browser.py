#!/usr/bin/env python3
"""Original Agent UI browser gate: disposable DB and loopback model/MCP only."""
import json,os,pathlib,socket,subprocess,tempfile,time,urllib.parse,urllib.request,uuid
root=pathlib.Path(__file__).resolve().parent.parent;base=urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL']);name='p85_ci_agent_browser_'+uuid.uuid4().hex
fixture=pathlib.Path(tempfile.mkdtemp(prefix='blinko-agent-browser-'));pg={**os.environ,'PGHOST':base.hostname or '127.0.0.1','PGPORT':str(base.port or 5432),'PGUSER':urllib.parse.unquote(base.username or ''),'PGPASSWORD':urllib.parse.unquote(base.password or ''),'PGDATABASE':'postgres'}
def sql(q,db='postgres'):subprocess.run(['psql','-X','-q','-v','ON_ERROR_STOP=1','-c',q],env={**pg,'PGDATABASE':db},check=True)
def port():
 with socket.socket() as s:s.bind(('127.0.0.1',0));return s.getsockname()[1]
api='http://127.0.0.1:'+str(port());mock_port=port();model='http://127.0.0.1:'+str(mock_port);server=mock=None;created=False
def call(path,data=None,token=None,method=None):
 headers={'content-type':'application/json'}
 if token:headers['authorization']='Bearer '+token
 with urllib.request.urlopen(urllib.request.Request(api+path,data=None if data is None else json.dumps(data).encode(),headers=headers,method=method),timeout=10) as response:return json.load(response)
try:
 sql('CREATE DATABASE '+name);created=True
 with (fixture/'mock.log').open('w') as mocklog,(fixture/'server.log').open('w') as log:
  mock=subprocess.Popen(['python3',str(root/'tests/support/agent_mock_server.py'),'--port',str(mock_port),'--log-dir',str(fixture/'mock')],cwd=root,stdout=mocklog,stderr=subprocess.STDOUT)
  for _ in range(60):
   try:urllib.request.urlopen(model+'/stats',timeout=1).close();break
   except Exception:time.sleep(.1)
  else:raise RuntimeError('model fixture readiness timeout')
  env={**os.environ,'BLINKO_DATABASE_URL':urllib.parse.urlunsplit(base._replace(path='/'+name)),'BLINKO_BIND':urllib.parse.urlsplit(api).netloc,'BLINKO_STORAGE_ROOT':str(fixture/'files'),'BLINKO_OPERATIONS_ROOT':str(fixture/'operations'),'BLINKO_WEB_DIR':str(root/'web/dist'),'BLINKO_MCP_ALLOWED_ORIGINS':model}
  for key in ('BLINKO_STORAGE_PROFILES','BLINKO_STORAGE_DEFAULT','BLINKO_STORAGE_RESTORE_PROFILES'):env.pop(key,None)
  server=subprocess.Popen([str(root/'target/release/blinko-native'),'all'],cwd=root,env=env,stdout=log,stderr=subprocess.STDOUT)
  for _ in range(100):
   try:call('/readyz');break
   except Exception:
    if server.poll() is not None:raise RuntimeError('app exited: '+str(fixture/'server.log'))
    time.sleep(.2)
  else:raise RuntimeError('app readiness timeout')
  token=call('/api/v2/setup/initialize',{'name':'ai-native-admin','password':'fixture-password'})['token']
  call('/api/v2/ai/config',{'enabled':True,'protocol':'openai-compatible','base_url':model+'/v1','model':'agent-browser-model','api_key':'agent-model-secret-key','timeout_ms':5000},token,'PUT')
  call('/api/v2/mcp-client/servers',{'name':'Agent fixture MCP','url':model+'/mcp','token':'agent-mcp-secret-key','enabled':True},token)
  sql("INSERT INTO accounts(name,password,role) SELECT 'ai-native-user',password,'user' FROM accounts WHERE name='ai-native-admin'; INSERT INTO notes(content,\"accountId\") SELECT 'AI notebook test content',id FROM accounts WHERE name='ai-native-admin'",name)
  subprocess.run(['npm','run','test:e2e','--','ai-agent.spec.ts']+(['--grep',os.environ['BLINKO_E2E_AI_GREP']] if os.environ.get('BLINKO_E2E_AI_GREP') else []),cwd=root/'web',env={**os.environ,'BLINKO_E2E_BASE_URL':api,'BLINKO_E2E_AGENT_MODEL_URL':model,'BLINKO_CHROMIUM_PATH':os.environ.get('BLINKO_CHROMIUM_PATH','/usr/bin/chromium')},check=True)
  logs=(fixture/'server.log').read_text();assert all(secret not in logs for secret in ['agent-model-secret-key','agent-mcp-secret-key'])
  print('Original Agent browser fixture passed; application log credential checks passed')
finally:
 for process in [server,mock]:
  if process:
   process.terminate()
   try:process.wait(timeout=15)
   except subprocess.TimeoutExpired:process.kill();process.wait()
 if created:sql('DROP DATABASE '+name+' WITH (FORCE)')
 print('Agent browser diagnostics: '+str(fixture))
