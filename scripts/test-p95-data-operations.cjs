const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const ts = require('../web/node_modules/typescript');
const dir = fs.mkdtempSync(path.join(os.tmpdir(),'p95-data-'));
for(const file of ['generated.ts','upstream-api/client.ts','upstream-api/dataOperations.ts']) {
 const target = path.join(dir,file.replace(/\.ts$/,'.js')); fs.mkdirSync(path.dirname(target),{recursive:true});
 fs.writeFileSync(target,ts.transpileModule(fs.readFileSync(path.join(__dirname,'../web/src',file),'utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2022}}).outputText);
}
const {parseNotesTransfer,operationDownloadName,downloadDataOperation} = require(path.join(dir,'upstream-api/dataOperations.js'));
const transfer={format:'blinko-notes-v1',notes:[{content:'中文 #标签',type:0,is_top:true,metadata:{source:'fixture'}}]};
assert.deepEqual(parseNotesTransfer(JSON.stringify(transfer)),transfer);
const portable={format:'blinko-notes-v2',version:2,source_namespace:'fixture',notes:[{content:'中文',type:1,source_id:'one',created_at:'2020-01-02T03:04:05.123+08:00',updated_at:'2020-01-02T03:04:05.123Z'}]};
assert.deepEqual(parseNotesTransfer(JSON.stringify(portable)),portable);
for(const crossing of ['9999-12-31T23:00:00.999999-02:00','0001-01-01T00:00:00.000001+02:00']) assert.throws(()=>parseNotesTransfer(JSON.stringify({...portable,notes:[{...portable.notes[0],created_at:crossing}]})));
for(const boundary of ['0001-01-01T02:00:00.000001+02:00','9999-12-31T21:59:59.999999-02:00']) {const input={...portable,notes:[{...portable.notes[0],created_at:boundary}]};assert.deepEqual(parseNotesTransfer(JSON.stringify(input)),input);}
for(const bad of [{...portable,version:1},{...portable,source_namespace:''},{...portable,notes:[{...portable.notes[0],created_at:'2020-01-02'}]},{...portable,notes:[portable.notes[0],portable.notes[0]]}]) assert.throws(()=>parseNotesTransfer(JSON.stringify(bad)));
for(const value of [null,{}, {format:'bko',notes:transfer.notes}, {...transfer,notes:[]}, {...transfer,notes:Array(1001).fill(transfer.notes[0])}, {...transfer,notes:[{content:'x',type:8}]}, {...transfer,notes:[{content:'x',type:0,id:1}]}, {...transfer,notes:[{content:'x',type:0,is_top:'yes'}]}, {...transfer,notes:[{content:'x',type:0,sort_order:1.5}]}]) assert.throws(()=>parseNotesTransfer(JSON.stringify(value)));
assert.throws(()=>parseNotesTransfer('{'),/Invalid notes JSON/);
assert.throws(()=>parseNotesTransfer('x'.repeat(8*1024*1024+1)),/8 MiB/);
const operation={id:'fixture',kind:'export.notes',state:'succeeded',processed:1,total:1,artifact:{},error_code:null};
assert.equal(operationDownloadName(operation),'blinko-fixture.json');
assert.equal(operationDownloadName({...operation,artifact:{name:'fixture.1.md'}}),'blinko-fixture.md');
assert.equal(operationDownloadName({...operation,artifact:{name:'fixture.1.zip'}}),'blinko-fixture.zip');
assert.equal(operationDownloadName({...operation,kind:'backup.create'}),'blinko-fixture.zip');
assert.throws(()=>operationDownloadName({...operation,state:'running'}));
assert.throws(()=>operationDownloadName({...operation,kind:'import.notes'}));
global.localStorage={getItem:()=>JSON.stringify({token:'fixture-session'})};
let clicks=0,created=0,revoked=0;
global.document={createElement:()=>({click:()=>clicks++,remove:()=>{}}),body:{appendChild:()=>{}}};
URL.createObjectURL=blob=>{assert.equal(blob.size,13);created++;return 'blob:fixture';};
URL.revokeObjectURL=url=>{assert.equal(url,'blob:fixture');revoked++;};
global.setTimeout=fn=>{fn();};
global.fetch=async(url,init)=>{assert.equal(url,'/api/v2/operations/fixture/download');assert.equal(init.method,'GET');return new Response('archive-bytes');};
(async()=>{
 try {
  await downloadDataOperation(operation); assert.equal(clicks,1);assert.equal(created,1);assert.equal(revoked,1);
  global.fetch=async()=>new Response('denied',{status:403}); await assert.rejects(downloadDataOperation(operation)); assert.equal(clicks,1);
  global.fetch=async()=>new Response(''); await assert.rejects(downloadDataOperation(operation),/empty/); assert.equal(clicks,1);
  console.log('P9.5 data transfer schema/bounds and real Blob download/rejection checks passed');
 } finally {fs.rmSync(dir,{recursive:true,force:true});}
})().catch(error=>{console.error(error);process.exitCode=1;});
