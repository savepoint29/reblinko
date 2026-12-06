#!/usr/bin/env python3
"""Real native startup and Agent assembly/admission; no provider calls."""
import json, os, re, pathlib, socket, subprocess, tempfile, time, urllib.parse, urllib.request, uuid
root = pathlib.Path(__file__).resolve().parent.parent
base = urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL'])
name = 'p85_ci_agent_startup_' + uuid.uuid4().hex
fixture = pathlib.Path(tempfile.mkdtemp(prefix='blinko-agent-startup-'))
pg = {**os.environ, 'PGHOST': base.hostname or '127.0.0.1', 'PGPORT': str(base.port or 5432), 'PGUSER': urllib.parse.unquote(base.username or ''), 'PGPASSWORD': urllib.parse.unquote(base.password or ''), 'PGDATABASE': 'postgres'}
def sql(command):
    subprocess.run(['psql', '-X', '-q', '-v', 'ON_ERROR_STOP=1', '-c', command], env=pg, check=True)
with socket.socket() as sock:
    sock.bind(('127.0.0.1', 0)); port = sock.getsockname()[1]
url = 'http://127.0.0.1:' + str(port)
def call(path, data=None, token=None, method=None):
    headers = {'content-type': 'application/json'}
    if token: headers['authorization'] = 'Bearer ' + token
    request = urllib.request.Request(url + path, data=None if data is None else json.dumps(data).encode(), headers=headers, method=method)
    with urllib.request.urlopen(request, timeout=10) as response: return json.load(response)
server = None
created = False
try:
    sql('CREATE DATABASE ' + name); created = True
    env = {**os.environ, 'BLINKO_DATABASE_URL': urllib.parse.urlunsplit(base._replace(path='/' + name)), 'BLINKO_BIND': '127.0.0.1:' + str(port), 'BLINKO_STORAGE_ROOT': str(fixture/'files'), 'BLINKO_OPERATIONS_ROOT': str(fixture/'operations')}
    for key in ('BLINKO_STORAGE_PROFILES','BLINKO_STORAGE_DEFAULT','BLINKO_STORAGE_RESTORE_PROFILES','BLINKO_WEB_DIR'): env.pop(key, None)
    with (fixture/'server.log').open('w') as log:
        server = subprocess.Popen([str(root/'target/release/blinko-native'), 'all'], cwd=fixture, env=env, stdout=log, stderr=subprocess.STDOUT)
        for _ in range(100):
            try: call('/readyz'); break
            except Exception:
                if server.poll() is not None: raise RuntimeError('native exited; see '+str(fixture/'server.log'))
                time.sleep(.2)
        else: raise RuntimeError('native readiness timeout')
        if os.environ.get('BLINKO_TEST_EMBEDDED_WEB') == '1':
            subprocess.run(['bash',str(root/'scripts/single-binary-smoke.sh')],cwd=fixture,env={**env,'BLINKO_SINGLE_BINARY_URL':url},check=True)
            html=(root/'web/dist/index.html').read_text()
            assets=re.findall(r'(?:src|href)="(/assets/[^" ]+\.(?:js|css))"',html)
            assert assets, 'built entry assets absent'
            for asset in assets:
                with urllib.request.urlopen(url+asset,timeout=10) as response:
                    assert response.read()==(root/'web/dist'/asset.lstrip('/')).read_bytes(), 'embedded asset differs: '+asset
            print('Embedded entry JavaScript/CSS bytes match final web build; empty-cwd fixture PASS')
        token = call('/api/v2/setup/initialize', {'name':'startup-admin','password':'fixture-password'})['token']
        call('/api/v2/ai/config', {'enabled':True,'protocol':'openai-compatible','base_url':'http://127.0.0.1:9/v1','model':'startup-fixture','timeout_ms':5000,'api_key':''}, token, 'PUT')
        catalog=call('/api/v2/ai/catalog',token=token)
        models=call('/api/v2/ai/models',token=token)
        assert catalog['defaults']['chat']==models['defaults']['chat'] and len(models['models'])==1
        import urllib.error
        directory=call('/api/v2/ai/agent/tools',token=token)
        assert {tool['name'] for tool in directory['builtin']}=={'notes.search','notes.get','notes.create','notes.update_content'}
        conversation=call('/api/v2/ai/agent/conversations',{'title':'Agent startup'},token)
        assert conversation['mode']=='agent'
        response=call('/api/v2/ai/agent/conversations/'+conversation['id']+'/runs',{'run_id':str(uuid.uuid4()),'text':'admission only','expected_version':conversation['version'],'parameters':{},'tools':{'builtin':['notes.search'],'remote':[]}},token)
        run=response['run'];assert run['selection']['model']=='startup-fixture' and run['selection']['model_id'] and run['selection']['configuration_revision']>=1
        assert response['tools'][0]['alias']=='notes_search' and response['phase']=='preparing'
        assert call('/api/v2/ai/agent/runs/'+run['id']+'/steps',token=token)==[]
        for path in ['/api/v2/ai/conversations/'+conversation['id'],'/api/v2/ai/runs/'+run['id']]:
            try: call(path,token=token)
            except urllib.error.HTTPError as error: assert error.code==404
            else: raise AssertionError('old text handler exposed Agent state')
        try: call('/api/v2/ai/agent/conversations')
        except urllib.error.HTTPError as error: assert error.code==401
        else: raise AssertionError('anonymous Agent list succeeded')
        paths=call('/api/v2/openapi.json')['paths']
        assert '/api/v2/ai/agent/runs/{id}/stream' in paths and '/api/v2/ai/agent/steps/{id}/decision' in paths
        cancelled=call('/api/v2/ai/agent/runs/'+run['id']+'/cancel',{},token)
        assert cancelled['status']=='cancelled'
        legacy_tools=call('/api/v2/ai/agent/tools',token=token)
        v2_tools=call('/api/v2/ai/agent/tools?capabilities_version=2',token=token)
        assert len(legacy_tools['builtin'])==4 and len(v2_tools['builtin'])==7
        c2=call('/api/v2/ai/agent/conversations',{'title':'AI5 startup'},token)
        v2=call('/api/v2/ai/agent/conversations/'+c2['id']+'/runs',{'run_id':str(uuid.uuid4()),'text':'admission only','expected_version':c2['version'],'parameters':{},'capabilities_version':2,'timezone':'America/Havana','tools':{'builtin':['notes.summarize_range','notes.stats','interaction.ask_user'],'remote':[]}},token)
        assert v2['capabilities_version']==2 and v2['timezone']=='America/Havana' and v2['server_time']
        reread=call('/api/v2/ai/agent/runs/'+v2['run']['id'],token=token)
        assert reread['timezone']=='America/Havana' and reread['source_status']=='valid'
        assert call('/api/v2/ai/agent/runs/'+v2['run']['id']+'/cancel',{},token)['status']=='cancelled'
        print('Native Agent v1/v2 startup/auth/contracts/scoped admission/cancel PASS (no provider call)')

finally:
    if server:
        server.terminate()
        try: server.wait(timeout=15)
        except subprocess.TimeoutExpired: server.kill(); server.wait()
    if created: sql('DROP DATABASE '+name+' WITH (FORCE)')
    print('Startup diagnostics: '+str(fixture))
