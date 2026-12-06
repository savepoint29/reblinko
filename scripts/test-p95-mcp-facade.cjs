const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const os = require('node:os');
const ts = require('../web/node_modules/typescript');
const Module = require('node:module');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'p95-mcp-'));
for (const file of ['generated.ts', 'upstream-api/client.ts', 'upstream-api/mcp.ts']) {
 const dest = path.join(dir, file.replace(/\.ts$/, '.js'));
 fs.mkdirSync(path.dirname(dest), { recursive: true });
 fs.writeFileSync(dest, ts.transpileModule(fs.readFileSync(path.join(__dirname, '../web/src', file), 'utf8'), {compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2022}}).outputText);
}
const { mcpRequest, parseMcpHeaders, projectMcpServer, mcpApi } = require(path.join(dir, 'upstream-api/mcp.js'));
const input = { name:' 中文 ',url:'https://example.test/mcp',type:'streamable-http',isEnabled:true };
assert.deepEqual(mcpRequest(input), {name:'中文',url:input.url,enabled:true});
assert.equal(Object.hasOwn(mcpRequest(input),'token'),false);
assert.equal(mcpRequest({...input,headers:{Authorization:'Bearer secret'}}).token,'secret');
assert.equal(mcpRequest({...input,headers:{}}).token,'');
for (const type of ['stdio','sse']) assert.throws(()=>mcpRequest({...input,type}), /supports Streamable HTTP/);
assert.throws(()=>parseMcpHeaders('{'),/valid JSON/);
for (const raw of ['null','[]','{"Authorization":1}']) assert.throws(()=>parseMcpHeaders(raw),/object of strings/);
assert.throws(()=>mcpRequest({...input,headers:{'X-Test':'foo'}}),/only an Authorization/);
assert.throws(()=>mcpRequest({...input,headers:{Authorization:'Basic secret'}}),/Bearer/);
assert.throws(()=>mcpRequest({...input,url:'ftp://test'}),/HTTP/);
assert.throws(()=>mcpRequest({...input,description:'unsupported'}),/descriptions/);
const row = {id:3,name:'中文',url:input.url,enabled:true,has_token:true,transport:'streamable-http'};
assert.deepEqual(projectMcpServer(row),{id:3,name:'中文',url:input.url,type:'streamable-http',isEnabled:true,hasToken:true});
const requests=[];
global.localStorage={getItem:()=>JSON.stringify({token:'local-session'})};
global.fetch=async (url,init)=>{
 requests.push({url,init});
 if(init.method==='DELETE') return new Response(null,{status:204});
 const body= url.endsWith('/tools') ? {tools:[{name:'fixture',description:'local mock',input_schema:{}}]} : init.method==='GET' ? {servers:[row],allowed_origins:[],legacy_import_available:false} : row;
 return new Response(JSON.stringify(body),{status:init.method==='POST' && !url.endsWith('/tools') ? 201 : 200,headers:{'content-type':'application/json'}});
};
(async()=>{
 try {
  assert.equal((await mcpApi.list())[0].hasToken,true);
  await mcpApi.create(input); await mcpApi.update(3,input);
  assert.equal((await mcpApi.probe(3)).toolCount,1);
  await mcpApi.delete(3);
  assert.ok(requests.every(r=>r.url.startsWith('/api/v2/mcp-client/servers')));
  assert.equal(JSON.parse(requests[2].init.body).token,undefined);
  global.fetch=async()=>new Response(JSON.stringify({error:{code:'invalid_input',message:'fixture failure'}}),{status:400});
  await assert.rejects(mcpApi.create(input));
  console.log('P9.5 MCP typed facade mapping, secret preservation, unsupported transport/header/input and mock native request/error checks passed');
 } finally {fs.rmSync(dir,{recursive:true,force:true});}
})().catch(error=>{console.error(error);process.exitCode=1;});
