import {test,expect,Page} from '@playwright/test';
test.use({actionTimeout:10000,navigationTimeout:20000});
const base=process.env.BLINKO_E2E_BASE_URL!;
const model=process.env.BLINKO_E2E_AI_MODEL_URL!;
function update(c:any){return {enabled:c.enabled,expected_revision:c.revision,models:c.models,defaults:c.defaults,providers:c.providers.map(({has_api_key,...p}:any)=>p)};}
async function login(page:Page,name='ai-native-admin') {
 await page.goto(base+'/signin');
 await page.locator('input').first().fill(name);
 await page.locator('input[name="password"]').fill('fixture-password');
 await page.locator('form button').last().click();
 await expect(page).toHaveURL(base+'/');
}
async function settings(page:Page) {
 await page.goto(base+'/settings?section=ai');
 await expect(page.getByRole('heading',{name:'AI configuration',exact:true})).toBeVisible();
}
test('admin catalog edit defaults keys and conflict',async({page})=>{
 await login(page);await settings(page);
 await expect(page.getByRole('button',{name:'Add provider',exact:true})).toBeVisible();
 await page.getByLabel('AI enabled',{exact:true}).check();
 await page.getByLabel('AI API base URL',{exact:true}).fill(model);
 await page.getByLabel('AI model',{exact:true}).fill('catalog-chat');
 await page.getByLabel('AI API key',{exact:true}).fill('ai-native-fixture-key');
 await page.getByRole('button',{name:'Save AI configuration',exact:true}).click();
 await expect(page.getByRole('status').filter({hasText:'AI configuration saved'})).toBeVisible();
 await expect(page.getByLabel('AI API key',{exact:true})).toHaveValue('');
 await page.getByRole('button',{name:'Add model',exact:true}).click();
 const rows=page.getByTestId('ai-model-editor');
 await rows.nth(1).getByLabel('Model label',{exact:true}).fill('Writer');
 await rows.nth(1).getByLabel('AI model',{exact:true}).fill('catalog-writer');
 await page.getByLabel('Writing default',{exact:true}).selectOption({label:'Writer'});
 await page.getByRole('button',{name:'Save AI configuration',exact:true}).click();
 await expect(page.getByRole('status').filter({hasText:'AI configuration saved'})).toBeVisible();
 await page.getByRole('button',{name:'Add provider',exact:true}).click();
 const providerRows=page.getByTestId('ai-provider-editor');
 await providerRows.nth(1).getByLabel('Provider name',{exact:true}).fill('Other provider');
 await providerRows.nth(1).getByLabel('AI API base URL',{exact:true}).fill(model);
 await page.getByRole('button',{name:'Add model',exact:true}).click();
 await rows.nth(2).getByLabel('Model label',{exact:true}).fill('Notes');
 await rows.nth(2).getByLabel('AI model',{exact:true}).fill('catalog-notes');
 await rows.nth(2).getByLabel('Model provider',{exact:true}).selectOption({label:'Other provider'});
 await page.getByLabel('Notes default',{exact:true}).selectOption({label:'Notes'});
 await page.getByRole('button',{name:'Save AI configuration',exact:true}).click();
 await expect(page.getByRole('status').filter({hasText:'AI configuration saved'})).toBeVisible();
 await rows.nth(0).getByLabel('AI model',{exact:true}).fill('unsaved-model');
 await rows.nth(0).getByRole('button',{name:'Test saved model',exact:true}).click();
 await expect(page.getByRole('status').filter({hasText:'AI connection successful'})).toBeVisible();
 const token=await page.evaluate(()=>JSON.parse(localStorage.getItem('blinkoToken')!).token);
 const headers={authorization:'Bearer '+token};
 const saved=await (await page.request.get(base+'/api/v2/ai/catalog',{headers})).json();
 expect(JSON.stringify(saved)).not.toContain('ai-native-fixture-key');
 expect(saved.providers[0].has_api_key).toBe(true);
 expect((await page.request.put(base+'/api/v2/ai/catalog',{headers,data:update(saved)})).ok()).toBeTruthy();
 await page.getByRole('button',{name:'Save AI configuration',exact:true}).click();
 await expect(page.getByRole('alert')).toBeVisible();
 await expect(rows.nth(0).getByLabel('AI model',{exact:true})).toHaveValue('unsaved-model');
 await page.getByRole('button',{name:'Reload saved configuration',exact:true}).click();
 await expect(rows.nth(0).getByLabel('AI model',{exact:true})).toHaveValue('catalog-chat');
});
test('conversation choice persists and deleted selection never falls back',async({page})=>{
 await login(page);
 const token=await page.evaluate(()=>JSON.parse(localStorage.getItem('blinkoToken')!).token);
 const headers={authorization:'Bearer '+token};
 const c=await (await page.request.get(base+'/api/v2/ai/catalog',{headers})).json();
 c.enabled=true;
 c.providers=[{...c.providers[0],enabled:true,base_url:model}];
 c.models=['catalog-chat','catalog-writer'].map((name,i)=>({id:crypto.randomUUID(),provider_id:c.providers[0].id,label:i?'Writer':'Chat model',model:name,enabled:true,budget:{context_window:16000,default_output_tokens:2048,max_output_tokens:2048}}));
 c.defaults={chat:c.models[0].id,writing:c.models[0].id,notes:c.models[0].id};
 expect((await page.request.put(base+'/api/v2/ai/catalog',{headers,data:update(c)})).ok()).toBeTruthy();
 const second=c.models[1];
 await page.setViewportSize({width:390,height:844});
 await page.goto(base+'/ai');
 await page.getByLabel('AI model selection',{exact:true}).selectOption(second.id);
 await page.getByLabel('AI message',{exact:true}).fill('model history question');
 await page.getByRole('button',{name:'Send AI message',exact:true}).click();
 await expect(page.getByTestId('ai-run-state')).toContainText('completed');
 await expect(page.getByTestId('ai-messages')).toContainText('catalog-writer');
 await page.reload();
 await page.getByRole('button',{name:'Conversations',exact:true}).click();
 await page.getByRole('button',{name:'model history question',exact:true}).click();
 await expect(page.getByTestId('ai-messages')).toContainText('catalog-writer');
 await page.getByRole('button',{name:'Conversations',exact:true}).click();
 await page.getByLabel('AI model selection',{exact:true}).selectOption(second.id);
 const saved=await (await page.request.get(base+'/api/v2/ai/catalog',{headers})).json();
 await page.request.put(base+'/api/v2/ai/catalog',{headers,data:{...update(saved),models:saved.models.filter((m:any)=>m.id!==second.id),defaults:{chat:saved.models[0].id,writing:saved.models[0].id,notes:saved.models[0].id}}});
 await page.getByRole('button',{name:'Refresh models',exact:true}).click();
 await expect(page.getByLabel('AI model selection',{exact:true})).toHaveValue(second.id);
 await expect(page.getByText('Selected model unavailable — choose another',{exact:true})).toBeAttached();
 await page.getByLabel('AI message',{exact:true}).fill('must not silently reroute');
 await expect(page.getByRole('button',{name:'Send AI message',exact:true})).toBeDisabled();
 await page.getByLabel('AI model selection',{exact:true}).selectOption('');
 await expect(page.getByRole('button',{name:'Send AI message',exact:true})).toBeEnabled();
});
for(const kind of ['save','test','models','stream'] as const) test(`same browser account switch discards delayed ${kind}`,async({page})=>{
 await login(page);await settings(page);
 let release!:()=>void;let reached!:()=>void;
 const hold=new Promise<void>(r=>release=r),entered=new Promise<void>(r=>reached=r);
 const pattern=kind==='save'?'**/api/v2/ai/catalog':kind==='test'?'**/api/v2/ai/models/*/test':kind==='models'?'**/api/v2/ai/models':'**/api/v2/ai/runs/*/stream';
 let intercepted=false;
 await page.route(pattern,async route=>{
  if(intercepted||(kind==='save'&&route.request().method()!=='PUT'))return route.continue();
  intercepted=true;const response=await route.fetch();reached();await hold;
  try{await route.fulfill({response});}catch{/* cancelled with the old session */}
 });
 if(kind==='save'){
  await page.getByTestId('ai-provider-editor').first().getByLabel('AI API key',{exact:true}).fill('ai-native-fixture-key');
  await page.getByRole('button',{name:'Save AI configuration',exact:true}).click();
 }else if(kind==='test')await page.getByRole('button',{name:'Test AI connection',exact:true}).click();
 else{
  await page.locator('a[href="/ai"]').first().dispatchEvent('click');
  if(kind==='stream'){
   await page.getByLabel('AI message',{exact:true}).fill('private account delayed answer');
   await page.getByRole('button',{name:'Send AI message',exact:true}).click();
  }
 }
 try{
  await Promise.race([entered,new Promise((_,reject)=>setTimeout(()=>reject(new Error('Delayed request did not reach server')),10000))]);
  await page.getByText('ai-native-admin',{exact:true}).first().dispatchEvent('click');
  await page.getByRole('menuitem',{name:/log.?out|退出登录/i}).click();
  await expect(page).toHaveURL(/\/signin/);
  // Preserve the same JS stores, using actual logout/login and SPA navigation.
  await page.locator('input').first().fill('ai-native-user');
  await page.locator('input[name="password"]').fill('fixture-password');
  await page.locator('form button').last().click();await expect(page).toHaveURL(base+'/');
  release();
  await page.locator('a[href="/ai"]').first().dispatchEvent('click');
  await expect(page.getByRole('heading',{name:'AI assistant',exact:true})).toBeVisible();
  await expect(page.getByLabel('AI API key',{exact:true})).toHaveCount(0);
  await expect(page.getByText('AI configuration saved',{exact:false})).toHaveCount(0);
  await expect(page.getByTestId('ai-messages')).toHaveCount(0);
  const state=await page.evaluate(()=>({admin:(window as any).store?.instance?.NativeAiCatalogStore?.admin,choice:(window as any).store?.instance?.NativeAiStore?.modelId,storage:JSON.stringify(localStorage)}));
  expect(state.admin??null).toBeNull();expect(state.choice??null).toBeNull();expect(state.storage).not.toContain('ai-native-fixture-key');
 }finally{release();}
});
test('three feature defaults, per turn switch, writing metadata and independent embeddings',async({page})=>{
 test.setTimeout(150000);await login(page);
 const token=await page.evaluate(()=>JSON.parse(localStorage.getItem('blinkoToken')!).token),headers={authorization:'Bearer '+token};
 const saved=await (await page.request.get(base+'/api/v2/ai/catalog',{headers})).json();
 const urls=[model,process.env.BLINKO_E2E_AI_WRITER_URL!,process.env.BLINKO_E2E_AI_NOTES_URL!];
 const providers=urls.map((base_url,i)=>({id:crypto.randomUUID(),name:['Chat provider','Writing provider','Notes provider'][i],enabled:true,protocol:'openai-compatible',base_url,timeout_ms:5000,api_key:''}));
 const models=providers.map((p,i)=>({id:crypto.randomUUID(),provider_id:p.id,label:['Chat choice','Writing choice','Notes choice'][i],model:['route-chat','route-writing','route-notes'][i],enabled:true,budget:{context_window:16000,default_output_tokens:2048,max_output_tokens:2048}}));
 expect((await page.request.put(base+'/api/v2/ai/catalog',{headers,data:{expected_revision:saved.revision,enabled:true,providers,models,defaults:{chat:models[0].id,writing:models[1].id,notes:models[2].id}}})).ok()).toBeTruthy();
 await page.goto(base+'/ai');
 await page.getByLabel('AI message',{exact:true}).fill('routing chat question');
 await page.getByRole('button',{name:'Send AI message',exact:true}).click();
 await expect(page.getByTestId('ai-run-state')).toContainText('completed');
 await expect(page.getByTestId('ai-messages')).toContainText('route-chat');
 await page.getByLabel('AI model selection',{exact:true}).selectOption(models[1].id);
 await page.getByLabel('AI message',{exact:true}).fill('second selected turn');
 await page.getByRole('button',{name:'Send AI message',exact:true}).click();
 await expect(page.getByTestId('ai-run-state')).toContainText('completed');
 await expect(page.getByTestId('ai-messages')).toContainText('route-writing');
 await page.getByLabel('AI message',{exact:true}).fill('slow request');
 await page.getByRole('button',{name:'Send AI message',exact:true}).click();
 await expect(page.getByTestId('ai-messages')).toContainText('Partial response');
 await expect(page.getByLabel('AI model selection',{exact:true})).toBeDisabled();
 await page.getByRole('button',{name:'Stop generation',exact:true}).click();
 await expect(page.getByTestId('ai-run-state')).toContainText('cancelled');
 await page.goto(base+'/');
 await page.getByRole('button',{name:'AI writing',exact:true}).first().click();
 await page.getByLabel('AI source text',{exact:true}).fill('route writing preview');
 await page.getByRole('button',{name:'Generate writing preview',exact:true}).click();
 await expect(page.getByTestId('ai-writing-model')).toContainText('route-writing');
 await expect(page.getByRole('button',{name:'Apply writing preview',exact:true})).toBeEnabled();
 await page.getByLabel('AI writing action',{exact:true}).selectOption('summarize');
 await page.getByRole('button',{name:'Generate writing preview',exact:true}).click();
 await expect(page.getByTestId('ai-writing-preview')).toContainText('Summary of source text');
 await expect(page.getByTestId('ai-writing-model')).toContainText('route-writing');
 await page.getByRole('button',{name:'Discard',exact:true}).click();
 await settings(page);
 await page.getByLabel('Enable note retrieval',{exact:true}).check();
 await page.getByLabel('Embedding API base URL',{exact:true}).fill(model);
 await page.getByLabel('Embedding model',{exact:true}).fill('routing-independent-embedding');
 await page.getByLabel('Embedding dimensions',{exact:true}).fill('2');
 await page.getByRole('button',{name:'Save embedding settings',exact:true}).click();
 await expect(page.getByTestId('rag-settings')).toContainText('Embedding settings saved');
 await page.getByRole('button',{name:'Preview rebuild',exact:true}).click();
 await page.getByRole('button',{name:'Confirm index rebuild',exact:true}).click();
 await expect(page.getByTestId('rag-settings')).toContainText('Indexed notes: 1 / 1',{timeout:30000});
 await page.goto(base+'/ai');
 await page.getByRole('button',{name:'Ask notes',exact:true}).click();
 await page.getByLabel('AI message',{exact:true}).fill('routing notebook');
 await page.getByRole('button',{name:'Send AI message',exact:true}).click();
 await expect(page.getByTestId('ai-run-state')).toContainText('completed');
 await expect(page.getByTestId('ai-messages')).toContainText('route-notes');
 await expect(page.getByRole('button',{name:/^N[0-9]+:C[0-9]+$/}).first()).toBeVisible();
});
