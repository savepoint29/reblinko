#!/usr/bin/env python3
"""AI-2 model routing browser gate. Owns disposable DB, files and loopback models."""
import json,os,pathlib,socket,subprocess,tempfile,time,urllib.parse,urllib.request,uuid
root=pathlib.Path(__file__).resolve().parent.parent
base=urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL']);name='p85_ci_ai_browser_'+uuid.uuid4().hex
fixture=pathlib.Path(tempfile.mkdtemp(prefix='blinko-ai-routing-'))
pg={**os.environ,'PGHOST':base.hostname or '127.0.0.1','PGPORT':str(base.port or 5432),'PGUSER':urllib.parse.unquote(base.username or ''),'PGPASSWORD':urllib.parse.unquote(base.password or ''),'PGDATABASE':'postgres'}
def sql(q,db='postgres'):subprocess.run(['psql','-X','-q','-v','ON_ERROR_STOP=1','-c',q],env={**pg,'PGDATABASE':db},check=True)
def port():
 with socket.socket() as s:s.bind(('127.0.0.1',0));return s.getsockname()[1]
api='http://127.0.0.1:'+str(port());model_port=port();model='http://127.0.0.1:'+str(model_port)+'/v1';server=None;mock=None;created=False;extra_mocks=[];extra_urls=[]
try:
 sql('CREATE DATABASE '+name);created=True
 with (fixture/'mock.log').open('w') as model_log,(fixture/'server.log').open('w') as log:
  mock=subprocess.Popen(['python3',str(root/'tests/support/rag_mock_server.py'),'--port',str(model_port),'--log-dir',str(fixture/'mock')],cwd=root,stdout=model_log,stderr=subprocess.STDOUT)
  for index in range(2):
   extra_port=port();extra_urls.append('http://127.0.0.1:'+str(extra_port)+'/v1')
   extra_mocks.append(subprocess.Popen(['python3',str(root/'tests/support/rag_mock_server.py'),'--port',str(extra_port),'--log-dir',str(fixture/('mock'+str(index+2)))],cwd=root,stdout=model_log,stderr=subprocess.STDOUT))
  env={**os.environ,'BLINKO_DATABASE_URL':urllib.parse.urlunsplit(base._replace(path='/'+name)),'BLINKO_BIND':urllib.parse.urlsplit(api).netloc,'BLINKO_STORAGE_ROOT':str(fixture/'files'),'BLINKO_OPERATIONS_ROOT':str(fixture/'operations'),'BLINKO_WEB_DIR':str(root/'web/dist')}
  for k in ('BLINKO_STORAGE_PROFILES','BLINKO_STORAGE_DEFAULT','BLINKO_STORAGE_RESTORE_PROFILES'):env.pop(k,None)
  server=subprocess.Popen([str(root/'target/release/blinko-native'),'all'],cwd=root,env=env,stdout=log,stderr=subprocess.STDOUT)
  for _ in range(100):
   try:urllib.request.urlopen(api+'/readyz',timeout=1).close();break
   except Exception:
    if server.poll() is not None:raise RuntimeError('app exited: '+str(fixture/'server.log'))
    time.sleep(.2)
  else:raise RuntimeError('readiness timeout')
  urllib.request.urlopen(urllib.request.Request(api+'/api/v2/setup/initialize',data=json.dumps({'name':'ai-native-admin','password':'fixture-password'}).encode(),headers={'content-type':'application/json'}),timeout=15).close()
  sql("INSERT INTO accounts(name,password,role) SELECT 'ai-native-user',password,'user' FROM accounts WHERE name='ai-native-admin'; INSERT INTO notes(content,\"accountId\") SELECT 'AI notebook test content',id FROM accounts WHERE name='ai-native-admin'",name)
  subprocess.run(['npm','run','test:e2e','--','ai-model-routing.spec.ts']+(['--grep',os.environ['BLINKO_E2E_AI_GREP']] if os.environ.get('BLINKO_E2E_AI_GREP') else []),cwd=root/'web',env={**os.environ,'BLINKO_E2E_BASE_URL':api,'BLINKO_E2E_AI_MODEL_URL':model,'BLINKO_E2E_AI_WRITER_URL':extra_urls[0],'BLINKO_E2E_AI_NOTES_URL':extra_urls[1],'BLINKO_CHROMIUM_PATH':os.environ.get('BLINKO_CHROMIUM_PATH','/usr/bin/chromium')},check=True)
  if not os.environ.get('BLINKO_E2E_AI_GREP'):
   records=lambda folder:[json.loads(line) for line in (fixture/folder/'requests.jsonl').read_text().splitlines()]
   first=records('mock');writer=records('mock2');notes=records('mock3')
   assert any(r['model']=='route-chat' for r in first),'chat did not reach chat endpoint'
   assert writer and all(r['model']=='route-writing' for r in writer),'writing endpoint/model mismatch'
   assert notes and all(r['model']=='route-notes' for r in notes),'notes endpoint/model mismatch'
   assert any(json.loads(line)['model']=='routing-independent-embedding' for line in (fixture/'mock/embeddings.jsonl').read_text().splitlines()),'embedding routing changed'
   assert not any(r['model']=='unsaved-model' for r in first),'connection test used unsaved model'
  logs=(fixture/'server.log').read_text();assert 'ai-native-fixture-key' not in logs,'model key appeared in application log'
  print('AI native original-entry browser fixture passed; private logs checked')
finally:
 for process in [server,mock]+extra_mocks:
  if process:
   process.terminate()
   try:process.wait(timeout=15)
   except subprocess.TimeoutExpired:process.kill();process.wait()
 if created:sql('DROP DATABASE '+name+' WITH (FORCE)')
 print('AI browser diagnostics: '+str(fixture))
