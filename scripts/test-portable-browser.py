#!/usr/bin/env python3
"""Targeted original-settings transfer browser fixture; owns only a fresh DB/root."""
import base64,json,os,pathlib,subprocess,tempfile,time,urllib.parse,urllib.request,uuid,zipfile
root=pathlib.Path(__file__).resolve().parent.parent
base=urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL'])
name='p85_ci_transfer_browser_'+uuid.uuid4().hex
fixture=pathlib.Path(tempfile.mkdtemp(prefix='blinko-transfer-browser-'))
pg_env={**os.environ,'PGHOST':base.hostname or 'localhost','PGPORT':str(base.port or 5432),'PGUSER':urllib.parse.unquote(base.username or ''),'PGPASSWORD':urllib.parse.unquote(base.password or ''),'PGDATABASE':'postgres'}
def sql(statement):subprocess.run(['psql','-X','-q','-v','ON_ERROR_STOP=1','-c',statement],env=pg_env,check=True)
api='http://127.0.0.1:33024'
created=False
server=None
try:
 sql('CREATE DATABASE '+name);created=True
 env={**os.environ,'BLINKO_DATABASE_URL':urllib.parse.urlunsplit(base._replace(path='/'+name)),'BLINKO_BIND':'127.0.0.1:33024','BLINKO_STORAGE_ROOT':str(fixture/'files'),'BLINKO_OPERATIONS_ROOT':str(fixture/'operations'),'BLINKO_WEB_DIR':str(root/'web/dist')}
 for key in ('BLINKO_STORAGE_PROFILES','BLINKO_STORAGE_DEFAULT'):env.pop(key,None)
 with open(fixture/'server.log','w') as log:
  server=subprocess.Popen([str(root/'target/release/blinko-native'),'all'],env=env,cwd=root,stdout=log,stderr=subprocess.STDOUT)
  for attempt in range(60):
   try:urllib.request.urlopen(api+'/readyz',timeout=1).close();break
   except Exception:
    if server.poll() is not None:raise RuntimeError('fixture exited; '+str(fixture/'server.log'))
    time.sleep(.5)
  else:raise RuntimeError('fixture readiness timeout')
  credentials={'name':'transfer-admin','password':'portable-local-browser-fixture'}
  request=urllib.request.Request(api+'/api/v2/setup/initialize',data=json.dumps(credentials).encode(),headers={'content-type':'application/json'})
  urllib.request.urlopen(request,timeout=15).close()
  image=base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6nS8AAAAASUVORK5CYII=')
  for filename,count,prefix in [('browser.zip',1,'browser-zip'),('cancel.zip',60,'browser-cancel')]:
   with zipfile.ZipFile(fixture/filename,'w',compression=zipfile.ZIP_STORED) as archive:
    archive.writestr('assets/图片%#.png',image)
    for index in range(count):
     archive.writestr(f'notes/{index}.md',f'---\nsource_namespace: {prefix}\nsource_id: "{index}"\ncreated_at: 2020-01-02T03:04:05.123456Z\nupdated_at: 2021-02-03T04:05:06.789123Z\ntype: 0\n---\n{prefix} note {index}\n![portable-image](../assets/图片%25%23.png)')
  fixture_env={**pg_env,'PGDATABASE':name}
  subprocess.run(['psql','-X','-q','-v','ON_ERROR_STOP=1','-c',"CREATE FUNCTION browser_cancel_delay() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF EXISTS(SELECT 1 FROM data_operations WHERE id=NEW.operation_id AND input->'notes'->0->>'source_namespace'='browser-cancel') THEN PERFORM pg_sleep(0.15); END IF; RETURN NEW; END $$; CREATE TRIGGER browser_cancel_delay BEFORE INSERT ON data_operation_items FOR EACH ROW EXECUTE FUNCTION browser_cancel_delay();"],env=fixture_env,check=True)
  subprocess.run(['npm','run','test:e2e','--','portable-transfer.spec.ts'],cwd=root/'web',env={**os.environ,'BLINKO_E2E_BASE_URL':api,'BLINKO_E2E_ARCHIVE':str(fixture/'browser.zip'),'BLINKO_E2E_CANCEL_ARCHIVE':str(fixture/'cancel.zip'),'BLINKO_CHROMIUM_PATH':os.environ.get('BLINKO_CHROMIUM_PATH','/usr/bin/chromium')},check=True)
  for attempt in range(100):
   remaining=subprocess.check_output(['psql','-X','-At','-c',"SELECT count(*) FROM attachments a JOIN portable_attachment_intents p ON p.attachment_id=a.id JOIN data_operations d ON d.id=p.operation_id WHERE d.state='cancelled' AND a.\"storageState\" IN ('pending','failed')"],env=fixture_env,text=True).strip()
   if remaining=='0':break
   time.sleep(.1)
  else:raise RuntimeError('canceled browser ZIP left uncleaned attachment intents')
  paths=set(subprocess.check_output(['psql','-X','-At','-c',"SELECT path FROM attachments WHERE \"storageState\"='ready'"],env=fixture_env,text=True).splitlines())
  for path in (fixture/'files').rglob('*'):
   if path.is_file() and '/api/file/'+path.relative_to(fixture/'files').as_posix() not in paths:raise RuntimeError('orphan object after browser cancellation: '+str(path))
  print('Browser cancellation durable cleanup and actual Local object/catalog reconciliation passed')
finally:
 if server:
  server.terminate()
  try:server.wait(timeout=15)
  except subprocess.TimeoutExpired:server.kill();server.wait()
 if created:sql('DROP DATABASE '+name+' WITH (FORCE)')
 print('Fixture diagnostics: '+str(fixture))
