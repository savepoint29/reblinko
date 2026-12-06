const assert = require('node:assert/strict');
const fs = require('node:fs');
const ts=require('../web/node_modules/typescript');const vm=require('node:vm');
const code=ts.transpileModule(fs.readFileSync(require('node:path').join(__dirname,'../web/src/capabilities.ts'),'utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS}}).outputText;
const c={};vm.runInNewContext(code,{exports:c,URL});
for (const id of ['hub', 'notifications']) assert.equal(c.isCapabilityEnabled(c.capabilities, id), false);
assert.equal(c.isCapabilityEnabled(c.capabilities, 'plugins'), true);
assert.equal(c.canEnterRoute(c.capabilities, ['notes', 'ai']), true);
assert.equal(c.canEnterRoute(c.capabilities, ['notes']), true);
for (const url of ['/ai-share/1', '/quickai', '/quicktool', '/hub']) assert.equal(c.isRouteEnabled(url), false, url);
assert.equal(c.isRouteEnabled('/plugin'), true);
assert.equal(c.isRouteEnabled('/?path=ai'), false);
assert.equal(c.isRouteEnabled('/ai'),true);
for(const url of ['/ai-share/1','/quickai','/quicktool'])assert.equal(c.isRouteEnabled(url,{...c.capabilities,ai:true}),false,url);
assert.equal(c.isRouteEnabled('/detail/1'), true);
console.log('capability route and hidden domain checks passed');

assert.equal(c.isCapabilityEnabled(c.capabilities,'oauth'),true);
assert.equal(c.isRouteEnabled('/oauth-callback?code=one-use'),true);
