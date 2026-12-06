#!/usr/bin/env python3
"""Own an isolated DB/server/object prefix for targeted Chromium P10 acceptance.
Run with the Python venv installed by start-test-s3.sh (boto3), after the full gate.
Only fixed loopback MinIO fixtures and newly created p85_ci_* DBs are changed.
"""
import base64,json,os,pathlib,shutil,subprocess,tempfile,time,urllib.parse,urllib.request,uuid
import boto3
root=pathlib.Path(__file__).resolve().parent.parent
base=urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL'])
name='p85_ci_browser_'+uuid.uuid4().hex
prefix='p10-browser-'+uuid.uuid4().hex
fixture=pathlib.Path(tempfile.mkdtemp(prefix='blinko-p10-browser-'))
pg_env=os.environ.copy()
pg_env.update(PGHOST=base.hostname or 'localhost',PGPORT=str(base.port or 5432),PGUSER=urllib.parse.unquote(base.username or ''),PGPASSWORD=urllib.parse.unquote(base.password or ''),PGDATABASE='postgres')
def sql(statement, database='postgres'):
 return subprocess.check_output(['psql','-X','-q','-t','-A','-v','ON_ERROR_STOP=1','-c',statement],env={**pg_env,'PGDATABASE':database},text=True).strip()
for key in ('AWS_PROFILE','AWS_DEFAULT_PROFILE'):os.environ.pop(key,None)
s3=boto3.client('s3',endpoint_url='http://127.0.0.1:9000',aws_access_key_id='minioadmin',aws_secret_access_key='minioadmin',region_name='us-east-1')
server=None
worker=None
created=False
api='http://127.0.0.1:33010'
def call(path, data, token=None, content_type='application/json'):
 body=json.dumps(data).encode() if content_type=='application/json' else data
 headers={'content-type':content_type}
 if token:headers['authorization']='Bearer '+token
 with urllib.request.urlopen(urllib.request.Request(api+path,data=body,headers=headers),timeout=15) as response:return json.load(response)
try:
 sql('CREATE DATABASE '+name);created=True
 profile={'id':'legacy','endpoint':'http://127.0.0.1:9000','bucket':'blinko-p10-contract','region':'us-east-1','access_key_id':'minioadmin','secret_access_key':'minioadmin','upload_prefix':prefix,'r2':False}
 env={**os.environ,'BLINKO_DATABASE_URL':urllib.parse.urlunsplit(base._replace(path='/'+name)),'BLINKO_BIND':'127.0.0.1:33010','BLINKO_STORAGE_ROOT':str(fixture/'files'),'BLINKO_OPERATIONS_ROOT':str(fixture/'operations'),'BLINKO_WEB_DIR':str(root/'web/dist'),'BLINKO_STORAGE_PROFILES':json.dumps([profile]),'BLINKO_STORAGE_DEFAULT':'legacy'}
 log=open(fixture/'server.log','w')
 server=subprocess.Popen([str(root/'target/release/blinko-native'),'server'],env=env,cwd=root,stdout=log,stderr=subprocess.STDOUT)
 for attempt in range(60):
  try:
   urllib.request.urlopen(api+'/healthz',timeout=1).close();break
  except Exception:
   if server.poll() is not None:raise RuntimeError('fixture server exited; inspect '+str(fixture/'server.log'))
   time.sleep(0.5)
 else:raise RuntimeError('fixture server startup timeout')
 credentials={'name':'p95-admin','password':'p95-local-browser-fixture'}
 call('/api/v2/setup/initialize',credentials)
 token=call('/api/v2/auth/login',credentials)['token']
 png=base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6nS8AAAAASUVORK5CYII=')
 resource=call('/api/v2/resources?name='+urllib.parse.quote('中文%20#图.png')+'&type=image%2Fpng',png,token,'application/octet-stream')
 resource['path']=resource['path'].replace('/api/storage/legacy/','/api/s3file/',1)
 path_literal=resource['path'].replace("'","''")
 sql(f"UPDATE attachments SET path='{path_literal}' WHERE id={int(resource['id'])}",name)
 test_env={**os.environ,'BLINKO_E2E_BASE_URL':api,'BLINKO_CHROMIUM_PATH':os.environ.get('BLINKO_CHROMIUM_PATH','/usr/bin/chromium'),'BLINKO_E2E_CDN_PROXY':'curl','BLINKO_E2E_LEGACY_RESOURCE':json.dumps(resource)}
 browser_spec=os.environ.get('BLINKO_P10_BROWSER_SPEC','p10-storage.spec.ts')
 if os.environ.get('BLINKO_P2_BROWSER_WORKER')=='1':
  worker=subprocess.Popen([str(root/'target/release/blinko-native'),'worker'],env=env,cwd=root,stdout=log,stderr=subprocess.STDOUT)
 browser_args=['npm','run','test:e2e','--',browser_spec]
 if os.environ.get('BLINKO_P10_BROWSER_GREP'):browser_args+=['--grep',os.environ['BLINKO_P10_BROWSER_GREP']]
 subprocess.run(browser_args,cwd=root/'web',env=test_env,check=True)
 # Restart without bootstrap overrides: the UI's persisted upload default must win.
 server.terminate();server.wait(timeout=15)
 env.pop('BLINKO_STORAGE_DEFAULT',None);env.pop('BLINKO_STORAGE_PROFILES',None)
 server=subprocess.Popen([str(root/'target/release/blinko-native'),'server'],env=env,cwd=root,stdout=log,stderr=subprocess.STDOUT)
 for attempt in range(60):
  try:
   urllib.request.urlopen(api+'/readyz',timeout=1).close();break
  except Exception:
   if server.poll() is not None:raise RuntimeError('restarted fixture server exited')
   time.sleep(0.5)
 else:raise RuntimeError('restarted fixture server readiness timeout')
 uploaded=call('/api/v2/resources?name=restart-check.png&type=image%2Fpng',png,token,'application/octet-stream')
 expected='/api/storage/legacy/'+prefix+'/'
 if not uploaded['path'].startswith(expected):raise RuntimeError('persisted upload destination lost after restart')
 key=uploaded['path'].removeprefix('/api/storage/legacy/')
 if s3.get_object(Bucket='blinko-p10-contract',Key=key)['Body'].read()!=png:raise RuntimeError('restart upload object bytes differ')
 print('Persisted UI upload destination after restart: actual MinIO object bytes verified')
finally:
 if worker:
  worker.terminate()
  try:worker.wait(timeout=15)
  except subprocess.TimeoutExpired:worker.kill();worker.wait()
 if server:
  server.terminate()
  try:server.wait(timeout=15)
  except subprocess.TimeoutExpired:server.kill();server.wait()
 # Direct staging keys are outside upload_prefix. The owned fixture DB records
 # their exact IDs, and the receipt must match before fixture cleanup removes one.
 if created and sql("SELECT to_regclass('direct_upload_sessions') IS NOT NULL",name)=='t':
  sessions=json.loads(sql("SELECT COALESCE(json_agg(json_build_object('id',id,'key',stage_key)),'[]'::json) FROM direct_upload_sessions WHERE profile_id='legacy' AND profile_snapshot->>'bucket'='blinko-p10-contract'",name))
  for item in sessions:
   if item['key']!='.blinko-staging/direct/'+item['id']:continue
   try:head=s3.head_object(Bucket='blinko-p10-contract',Key=item['key'])
   except s3.exceptions.ClientError as error:
    if error.response.get('ResponseMetadata',{}).get('HTTPStatusCode')==404:continue
    raise
   if head.get('Metadata',{}).get('blinko-session')==item['id']:
    s3.delete_object(Bucket='blinko-p10-contract',Key=item['key'])
 # Delete only keys created beneath this invocation's unique fixture prefix.
 for page in s3.get_paginator('list_objects_v2').paginate(Bucket='blinko-p10-contract',Prefix=prefix+'/'):
  for item in page.get('Contents',[]):s3.delete_object(Bucket='blinko-p10-contract',Key=item['Key'])
 if created:sql('DROP DATABASE '+name+' WITH (FORCE)')
 print('Fixture directory (server diagnostics): '+str(fixture))
