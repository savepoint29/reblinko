const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm');
const ts=require('../web/node_modules/typescript');const result={};
const filename='web/src/upstream-api/resource-resolver.ts';
if(fs.existsSync(filename))vm.runInNewContext(ts.transpileModule(fs.readFileSync(filename,'utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2022}}).outputText,{exports:result,URL,location:{origin:'https://notes.example'}});
assert.equal(typeof result.resolveResource,'function','unified resource resolver must exist');
const resolve=v=>result.resolveResource(v,'https://notes.example');
for(const prefix of ['/api/file/','/api/s3file/','/api/storage/r2-main/']){
 const path=prefix+'中文/字面%20#空 格.pdf';
 assert.equal(resolve(path).path,path);assert.equal(resolve('https://notes.example'+path).path,path);
 const fromUri=result.resolveResource(encodeURI(path).replace('#','%23'),'https://notes.example','uri');
 assert.equal(fromUri.path,path);
}
assert.equal(resolve('/api/v2/resources/17/content').attachmentId,17);
assert.equal(resolve('/api/v2/resources/0/content').kind,'unsupported');
assert.equal(resolve('/api/v2/resources/17/content?token=bad').kind,'unsupported');
assert.equal(result.stableAttachmentReference(17),'/api/v2/resources/17/content');
assert.equal(resolve('https://notes.example:443/api/file/a.png').path,'/api/file/a.png');
assert.equal(result.resolveResource('https://notes.example/api/file/a%2520%23.png?download=true#page','https://notes.example','uri').path,'/api/file/a%20#.png');
assert.equal(resolve('https://cdn.example/api/file/a.png').kind,'external');
assert.equal(resolve('blob:https://notes.example/abc').kind,'temporary');
for(const bad of ['relative.png','/uploads/a.png','//cdn.example/a.png','javascript:alert(1)','/api/storage/bad.profile/a','/api/file/../secret','/api/file/a?token=long-lived'])assert.equal(resolve(bad).kind,'unsupported',bad);
console.log('Resource classification: exact/URI Unicode, percent, hash, external, temporary and invalid cases passed');
