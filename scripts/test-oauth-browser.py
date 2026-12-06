#!/usr/bin/env python3
"""Owns an isolated PostgreSQL DB and loopback RSA-signed OIDC/browser fixture."""
import base64,hashlib,html,http.server,json,os,pathlib,secrets,subprocess,tempfile,threading,time,urllib.parse,urllib.request,uuid
root=pathlib.Path(__file__).resolve().parent.parent
base=urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL']);name='p85_ci_oauth_browser_'+uuid.uuid4().hex
fixture=pathlib.Path(tempfile.mkdtemp(prefix='blinko-oauth-browser-'))
pg={**os.environ,'PGHOST':base.hostname or 'localhost','PGPORT':str(base.port or 5432),'PGUSER':urllib.parse.unquote(base.username or ''),'PGPASSWORD':urllib.parse.unquote(base.password or ''),'PGDATABASE':'postgres'}
def sql(statement,db='postgres'):subprocess.run(['psql','-X','-q','-v','ON_ERROR_STOP=1','-c',statement],env={**pg,'PGDATABASE':db},check=True)
def b64(v):return base64.urlsafe_b64encode(v).decode().rstrip('=')
api='http://127.0.0.1:33025';issuer='http://127.0.0.1:33026';authorizations={};codes={};accesses={}
class Provider(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args):pass
 def reply(self,value,status=200,content='application/json'):
  data=(json.dumps(value) if content=='application/json' else value).encode();self.send_response(status);self.send_header('Content-Type',content);self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
 def redirect(self,url):self.send_response(303);self.send_header('Location',url);self.end_headers()
 def do_GET(self):
  path=urllib.parse.urlsplit(self.path);q=dict(urllib.parse.parse_qsl(path.query))
  if path.path=='/.well-known/openid-configuration':return self.reply({'issuer':issuer,'authorization_endpoint':issuer+'/authorize','token_endpoint':issuer+'/token','jwks_uri':issuer+'/jwks','userinfo_endpoint':issuer+'/userinfo','id_token_signing_alg_values_supported':['RS256']})
  if path.path=='/jwks':return self.reply(json.loads((root/'runtimes/native/tests/fixtures/oauth/jwks.json').read_text()))
  if path.path=='/userinfo':return self.reply({'sub':accesses.get(self.headers.get('Authorization','').removeprefix('Bearer '),'unknown'),'email':'same@example.test'})
  if path.path=='/authorize':
   assert q['client_id']=='browser-client' and q['code_challenge_method']=='S256' and q['redirect_uri']==api+'/api/v2/oauth/browser/callback'
   ticket=secrets.token_urlsafe(20);authorizations[ticket]=q
   return self.reply('<!doctype html><html><body><h1>Local identity provider</h1>'+''.join(f'<p><a href="/decision?ticket={ticket}&user={user}">{text}</a></p>' for user,text in [('admin','Authorize administrator'),('user','Authorize new user'),('deny','Deny authorization')])+'</body></html>',content='text/html')
  if path.path=='/decision':
   auth=authorizations.pop(q['ticket']);params={'state':auth['state']}
   if q['user']=='deny':params['error']='access_denied'
   else:code=secrets.token_urlsafe(24);codes[code]={**auth,'sub':'browser-'+q['user']};params['code']=code
   return self.redirect(auth['redirect_uri']+'?'+urllib.parse.urlencode(params))
  self.reply({},404)
 def do_POST(self):
  f=dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers['Content-Length'])).decode()));auth=codes.pop(f['code'])
  assert f['client_id']=='browser-client' and f['client_secret']=='browser-secret' and f['redirect_uri']==auth['redirect_uri']
  assert b64(hashlib.sha256(f['code_verifier'].encode()).digest())==auth['code_challenge']
  now=int(time.time());claims={'iss':issuer,'aud':'browser-client','sub':auth['sub'],'nonce':auth['nonce'],'iat':now,'exp':now+300,'auth_time':now}
  payload=b64(json.dumps({'alg':'RS256','kid':'test-key'}).encode())+'.'+b64(json.dumps(claims).encode())
  signature=subprocess.check_output(['openssl','dgst','-sha256','-sign',str(root/'runtimes/native/tests/fixtures/oauth/rsa-private.der'),'-keyform','DER'],input=payload.encode())
  access=secrets.token_urlsafe(24);accesses[access]=auth['sub'];self.reply({'access_token':access,'token_type':'Bearer','id_token':payload+'.'+b64(signature)})
server=None;mock=None;created=False
try:
 sql('CREATE DATABASE '+name);created=True
 mock=http.server.ThreadingHTTPServer(('127.0.0.1',33026),Provider);threading.Thread(target=mock.serve_forever,daemon=True).start()
 env={**os.environ,'BLINKO_DATABASE_URL':urllib.parse.urlunsplit(base._replace(path='/'+name)),'BLINKO_BIND':'127.0.0.1:33025','BLINKO_PUBLIC_URL':api,'BLINKO_OAUTH_PRIVATE_ISSUERS':issuer,'BLINKO_STORAGE_ROOT':str(fixture/'files'),'BLINKO_OPERATIONS_ROOT':str(fixture/'operations'),'BLINKO_WEB_DIR':str(root/'web/dist')}
 for k in ('BLINKO_STORAGE_PROFILES','BLINKO_STORAGE_DEFAULT'):env.pop(k,None)
 with open(fixture/'server.log','w') as log:
  server=subprocess.Popen([str(root/'target/release/blinko-native'),'all'],cwd=root,env=env,stdout=log,stderr=subprocess.STDOUT)
  for _ in range(60):
   try:urllib.request.urlopen(api+'/readyz',timeout=1).close();break
   except Exception:
    if server.poll() is not None:raise RuntimeError('fixture exited: '+str(fixture/'server.log'))
    time.sleep(.5)
  else:raise RuntimeError('readiness timeout')
  urllib.request.urlopen(urllib.request.Request(api+'/api/v2/setup/initialize',data=json.dumps({'name':'oauth-browser-admin','password':'fixture-password'}).encode(),headers={'content-type':'application/json'}),timeout=15).close()
  sql("INSERT INTO oauth_providers(id,config) VALUES('github-fixture','{\"id\":\"github-fixture\",\"name\":\"GitHub fixture\",\"kind\":\"github\",\"client_id\":\"fixture\",\"client_secret\":\"fixture\",\"issuer\":\"https://github.com\",\"enabled\":true}'); INSERT INTO oauth_identities(provider_id,subject,account_id) SELECT 'github-fixture','fixture-admin',id FROM accounts WHERE name='oauth-browser-admin'",name)
  sql("INSERT INTO config(key,config) VALUES('isAllowRegister','{\"value\":true}')",name)
  subprocess.run(['npm','run','test:e2e','--','oauth.spec.ts'],cwd=root/'web',env={**os.environ,'BLINKO_E2E_BASE_URL':api,'BLINKO_E2E_OIDC_ISSUER':issuer,'BLINKO_CHROMIUM_PATH':os.environ.get('BLINKO_CHROMIUM_PATH','/usr/bin/chromium')},check=True)
  logs=(fixture/'server.log').read_text()
  for secret in ['browser-secret','?state=','?code=','code_verifier','access_token','id_token']:
   assert secret not in logs,'OAuth secret/code must not appear in server logs'
  print('OAuth browser fixture passed; server logs contain no callback queries or provider secrets')
finally:
 if server:
  server.terminate()
  try:server.wait(timeout=15)
  except subprocess.TimeoutExpired:server.kill();server.wait()
 if mock:mock.shutdown();mock.server_close()
 if created:sql('DROP DATABASE '+name+' WITH (FORCE)')
 print('OAuth diagnostics: '+str(fixture))
