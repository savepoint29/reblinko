import { test, expect, Page } from '@playwright/test';
const base = process.env.BLINKO_E2E_BASE_URL!;
const model = process.env.BLINKO_E2E_AGENT_MODEL_URL!;
async function login(page: Page, name = 'ai-native-admin') {
    await page.goto(base + '/signin');
    await page.locator('input').first().fill(name);
    await page.locator('input[name="password"]').fill('fixture-password');
    await page.locator('form button').last().click();
    await expect(page).toHaveURL(base + '/');
}
async function headers(page: Page) { return { authorization: 'Bearer ' + await page.evaluate(() => JSON.parse(localStorage.getItem('blinkoToken')!).token) }; }
async function enter(page: Page) { await page.goto(base + '/ai'); const auth = await headers(page); const tools = await page.request.get(base + '/api/v2/ai/agent/tools', { headers: auth }); expect(tools.status()).toBe(200); await page.getByRole('button', { name: 'Agent', exact: true }).click(); await expect(page.getByTestId('native-agent-workspace')).toBeVisible(); }
async function send(page: Page, text: string) { await page.getByLabel('Agent message', { exact: true }).fill(text); await page.getByRole('button', { name: 'Send Agent message', exact: true }).click(); }
async function notes(page: Page) { return (await (await page.request.get(base + '/api/v2/notes?size=500', { headers: await headers(page) })).json()).items; }
async function stats(page: Page) { return (await page.request.get(model + '/stats')).json(); }
test('original read tools and mobile Agent workspace', async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await login(page);
    await enter(page);
    await expect(page.getByRole('checkbox', { name: 'notes.search', exact: true })).toBeChecked();
    await expect(page.getByRole('checkbox', { name: 'notes.create', exact: true })).not.toBeChecked();
    await send(page, 'agent-read');
    await expect(page.getByTestId('agent-run-state')).toContainText('completed');
    await expect(page.getByTestId('agent-messages')).toContainText('Found your notebook.');
    expect(await page.getByLabel('Agent message', { exact: true }).evaluate(e => { const r = e.getBoundingClientRect(); return r.left >= 0 && r.right <= innerWidth; })).toBe(true);
});
test('confirmed create, denial and refresh never duplicate notes', async ({ page }) => {
    await page.setViewportSize({width:390,height:844});
    await login(page);
    await enter(page);
    await page.getByRole('button', { name: 'New Agent conversation', exact: true }).click();
    const before = (await notes(page)).length;
    await page.getByRole('checkbox', { name: 'notes.create', exact: true }).check();
    await send(page, 'agent-create');
    await expect(page.getByTestId('agent-approval')).toBeVisible();
    expect((await notes(page)).length).toBe(before);
    await page.getByRole('button', { name: 'Approve tool call', exact: true }).click();
    await expect(page.getByTestId('agent-run-state')).toContainText('completed');
    expect((await notes(page)).length).toBe(before + 1);
    await page.reload();
    await expect(page.getByTestId('native-agent-workspace')).toBeVisible();
    expect((await notes(page)).length).toBe(before + 1);
    await page.getByRole('checkbox', { name: 'notes.create', exact: true }).check();
    await send(page, 'agent-create denied');
    await expect(page.getByTestId('agent-approval')).toBeVisible();
    await page.getByRole('button', { name: 'Deny tool call', exact: true }).click();
    await expect(page.getByTestId('agent-run-state')).toContainText('completed');
    expect((await notes(page)).length).toBe(before + 1);
    await expect(page.getByTestId('agent-messages')).toContainText('Request declined.');
});
test('a newer human edit cannot be overwritten by an approved proposal', async ({ page }) => {
    await login(page);
    const auth = await headers(page);
    const response = await page.request.post(base + '/api/v2/notes', { headers: auth, data: { content: 'Original edit fixture', note_type: 0 } });
    expect(response.status()).toBe(201);
    const note = await response.json();
    await enter(page);
    await page.getByRole('button', { name: 'New Agent conversation', exact: true }).click();
    await page.getByRole('checkbox', { name: 'notes.update_content', exact: true }).check();
    await send(page, 'agent-edit ' + note.id);
    await expect(page.getByTestId('agent-approval')).toContainText('Original edit fixture');
    await expect(page.getByTestId('agent-approval')).toContainText('Agent edited fixture note');
    expect((await page.request.patch(base + '/api/v2/notes/' + note.id, { headers: auth, data: { content: 'Human edit wins' } })).status()).toBe(200);
    await page.getByRole('button', { name: 'Approve tool call', exact: true }).click();
    await expect(page.getByTestId('agent-run-state')).toContainText('completed');
    const current = await (await page.request.get(base + '/api/v2/notes/' + note.id, { headers: auth })).json();
    expect(current.content).toBe('Human edit wins');
    await expect(page.getByTestId('agent-steps')).toContainText('failed');
});
test('remote read hint still needs confirmation and sends to the chosen MCP', async ({ page }) => {
    await login(page);
    await enter(page);
    await page.getByRole('button', { name: 'New Agent conversation', exact: true }).click();
    await page.getByRole('button', { name: /Discover.*Agent fixture MCP/ }).click();
    await page.getByRole('checkbox', { name: /echo/ }).check();
    const before = await stats(page);
    await send(page, 'agent-mcp');
    await expect(page.getByTestId('agent-approval')).toBeVisible();
    expect((await stats(page)).calls.length).toBe(before.calls.length);
    await expect(page.getByTestId('agent-approval')).toContainText('Agent fixture MCP');
    await page.getByRole('button', { name: 'Approve tool call', exact: true }).click();
    await expect(page.getByTestId('agent-run-state')).toContainText('completed');
    const after = await stats(page);
    expect(after.calls.length).toBe(before.calls.length + 1);
    expect(after.calls.at(-1).authorized).toBe(true);
    expect(after.calls.at(-1).name).toBe('echo');
});
test('stop after remote dispatch records unknown without a resend', async ({ page }) => {
    await login(page);
    await enter(page);
    await page.getByRole('button', { name: 'New Agent conversation', exact: true }).click();
    await page.getByRole('button', { name: /Discover.*Agent fixture MCP/ }).click();
    await page.getByRole('checkbox', { name: /echo/ }).check();
    const before = await stats(page);
    await send(page, 'agent-mcp slow');
    await expect(page.getByTestId('agent-approval')).toBeVisible();
    await page.getByRole('button', { name: 'Approve tool call', exact: true }).click();
    await expect.poll(async () => (await stats(page)).calls.length).toBe(before.calls.length + 1);
    await page.getByRole('button', { name: 'Stop Agent run', exact: true }).click();
    await expect(page.getByTestId('agent-steps')).toContainText('outcome_unknown');
    await expect.poll(async () => (await stats(page)).closed).toBeGreaterThan(before.closed);
    await page.reload();
    await expect(page.getByTestId('native-agent-workspace')).toBeVisible();
    await expect(page.getByTestId('agent-steps')).toContainText('outcome_unknown');
    expect((await stats(page)).calls.length).toBe(before.calls.length + 1);
});
async function switchAccount(page: Page) {
    await page.getByText('ai-native-admin', { exact: true }).first().dispatchEvent('click');
    await page.getByRole('menuitem', { name: /log.?out|退出登录/i }).click();
    await expect(page).toHaveURL(/\/signin/);
    await page.locator('input').first().fill('ai-native-user');
    await page.locator('input[name="password"]').fill('fixture-password');
    await page.locator('form button').last().click();
    await expect(page).toHaveURL(base + '/');
}
test('a held tools reply cannot repopulate another account', async ({ page }) => {
    await login(page);
    await page.goto(base + '/ai');
    let release!: () => void, entered!: () => void;
    const gate = new Promise<void>(r => release = r), ready = new Promise<void>(r => entered = r);
    await page.route(url => url.pathname === '/api/v2/ai/agent/tools', async (route) => { const response = await route.fetch(); entered(); await gate; try {
        await route.fulfill({ response });
    }
    catch { } });
    await page.getByRole('button', { name: 'Agent', exact: true }).click();
    await ready;
    await switchAccount(page);
    release();
    await page.locator('a[href="/ai"]').first().dispatchEvent('click');
    await page.getByRole('button', { name: 'Agent', exact: true }).click();
    await expect(page.getByTestId('native-agent-workspace')).toBeVisible();
    await expect(page.getByTestId('agent-messages')).not.toContainText('AI notebook');
    expect(await page.evaluate(() => { const s = (window as any).store.instance.NativeAgentStore; return s.input === '' && s.steps.length === 0 && s.selected.every((k: string) => !k.includes('remote')); })).toBe(true);
});
test('leaving Agent aborts a held stream without restarting it', async ({ page }) => {
    await login(page);
    await enter(page);
    await page.getByRole('button', { name: 'New Agent conversation', exact: true }).click();
    let release!: () => void, entered!: () => void;
    const gate = new Promise<void>(r => release = r), ready = new Promise<void>(r => entered = r);
    await page.route('**/api/v2/ai/agent/runs/*/stream', async (route) => { entered(); await gate; try {
        await route.continue();
    }
    catch { } });
    const before = await stats(page);
    await send(page, 'agent-read');
    await ready;
    const cancelled=page.waitForResponse(r=>r.url().includes('/api/v2/ai/agent/runs/')&&r.url().endsWith('/cancel'));
    await page.getByRole('button', { name: 'Chat', exact: true }).click();
    await cancelled;
    release();
    await expect(page.getByTestId('native-agent-workspace')).toHaveCount(0);
    await expect(page.getByLabel('AI message', { exact: true })).toBeVisible();
    await expect.poll(async () => page.evaluate(() => { const s = (window as any).store.instance.NativeAgentStore; return s.steps.length === 0 && s.messages.length === 0 && !s.busy; })).toBe(true);
    expect((await stats(page)).models.length).toBe(before.models.length);
});
for (const committed of [false, true])
    test(`account switch isolates a held ${committed ? 'committed' : 'undispatched'} approval`, async ({ page }) => {
        await login(page);
        await enter(page);
        await page.getByRole('button', { name: 'New Agent conversation', exact: true }).click();
        await page.getByRole('checkbox', { name: 'notes.create', exact: true }).check();
        await send(page, 'agent-create');
        await expect(page.getByTestId('agent-approval')).toBeVisible();
        let release!: () => void, entered!: () => void;
        const gate = new Promise<void>(r => release = r), ready = new Promise<void>(r => entered = r);
        await page.route('**/api/v2/ai/agent/steps/*/decision', async (route) => { const response = committed ? await route.fetch() : null; entered(); await gate; try {
            if (response)
                await route.fulfill({ response });
            else
                await route.continue();
        }
        catch { } });
        await page.getByRole('button', { name: 'Approve tool call', exact: true }).click();
        await ready;
        await switchAccount(page);
        release();
        await page.locator('a[href="/ai"]').first().dispatchEvent('click');
        await page.getByRole('button', { name: 'Agent', exact: true }).click();
        await expect(page.getByTestId('native-agent-workspace')).toBeVisible();
        await expect.poll(async () => page.evaluate(() => { const s = (window as any).store.instance.NativeAgentStore; return s.steps.length === 0 && s.messages.length === 0 && s.input === '' && s.run === null; })).toBe(true);
        await expect(page.getByTestId('agent-messages')).not.toContainText('Agent created fixture note');
    });
test('lost admission reply retries the identical UUID and selection',async({page})=>{
 await login(page);await enter(page);await page.getByRole('button',{name:'New Agent conversation',exact:true}).click();
 const bodies:unknown[]=[];let first=true;
 await page.route('**/api/v2/ai/agent/conversations/*/runs',async route=>{bodies.push(route.request().postDataJSON());if(first){first=false;await route.fetch();await route.abort('failed');}else await route.continue();});
 await send(page,'agent-read');await expect(page.getByRole('button',{name:'Send Agent message',exact:true})).toContainText('Retry same request');await page.getByRole('button',{name:'Send Agent message',exact:true}).click();
 await expect(page.getByTestId('agent-run-state')).toContainText('completed');expect(bodies).toHaveLength(2);expect(bodies[1]).toEqual(bodies[0]);await expect(page.getByTestId('agent-messages')).toContainText('Found your notebook.');
});
test('a held completed stream reply cannot restore the previous account',async({page})=>{
 await login(page);await enter(page);await page.getByRole('button',{name:'New Agent conversation',exact:true}).click();
 let release!:()=>void,entered!:()=>void;const gate=new Promise<void>(r=>release=r),ready=new Promise<void>(r=>entered=r);
 await page.route('**/api/v2/ai/agent/runs/*/stream',async route=>{const response=await route.fetch();entered();await gate;try{await route.fulfill({response});}catch{}});
 await send(page,'agent-read');await ready;await switchAccount(page);release();await page.locator('a[href="/ai"]').first().dispatchEvent('click');await page.getByRole('button',{name:'Agent',exact:true}).click();
 await expect(page.getByTestId('native-agent-workspace')).toBeVisible();await expect.poll(async()=>page.evaluate(()=>{const s=(window as any).store.instance.NativeAgentStore;return s.steps.length===0&&s.messages.length===0&&s.run===null;})).toBe(true);
});

test('signout cancels an undispatched stream with its original bearer',async({page})=>{
 await login(page);await enter(page);await page.getByRole('button',{name:'New Agent conversation',exact:true}).click();
 const oldHeaders=await headers(page),before=await stats(page);let release!:()=>void,entered!:()=>void,runId='';
 const gate=new Promise<void>(r=>release=r),ready=new Promise<void>(r=>entered=r);const cancelHeaders:string[]=[];
 page.on('request',r=>{if(r.url().endsWith('/cancel'))cancelHeaders.push(r.headers()['authorization']);});
 await page.route('**/api/v2/ai/agent/runs/*/stream',async route=>{
  runId=route.request().url().split('/').at(-2)!;entered();await gate;
  try{const response=await route.fetch();await route.fulfill({response});}catch{}
 });
 try{
  await send(page,'agent-read');await ready;await switchAccount(page);
  const snapshot=await page.request.get(base+'/api/v2/ai/agent/runs/'+runId,{headers:oldHeaders});
  expect(snapshot.status()).toBe(200); // Logout is stateless: the old bearer remains valid.
  await expect.poll(async()=> (await (await page.request.get(base+'/api/v2/ai/agent/runs/'+runId,{headers:oldHeaders})).json()).run.status,{timeout:2500}).toBe('cancelled');
  expect(cancelHeaders).toContain(oldHeaders.authorization);release();
  await page.locator('a[href="/ai"]').first().dispatchEvent('click');await page.getByRole('button',{name:'Agent',exact:true}).click();await expect(page.getByTestId('native-agent-workspace')).toBeVisible();
  expect((await stats(page)).models.length).toBe(before.models.length);
  await expect.poll(async()=>page.evaluate(()=>{const s=(window as any).store.instance.NativeAgentStore;return s.steps.length===0&&s.messages.length===0&&s.run===null;})).toBe(true);
 }finally{release();}
});

test('MCP selection rejects replacement and approval binds the rediscovered destination',async({page})=>{
 await login(page);await enter(page);await page.getByRole('button',{name:'New Agent conversation',exact:true}).click();await page.getByRole('button',{name:/Discover.*Agent fixture MCP/}).click();await page.getByRole('checkbox',{name:/echo/}).check();
 const auth=await headers(page);const servers=await (await page.request.get(base+'/api/v2/mcp-client/servers',{headers:auth})).json();const server=servers.servers.find((s:any)=>s.name==='Agent fixture MCP');
 const updated=await page.request.put(base+'/api/v2/mcp-client/servers/'+server.id,{headers:auth,data:{name:'Agent replacement MCP',url:model+'/mcp/',enabled:true}});expect(updated.status()).toBe(200);
 expect((await page.request.post(base+'/api/v2/ai/agent/servers/'+server.id+'/tools',{headers:auth})).status()).toBe(200);
 const before=await stats(page);const admission=page.waitForResponse(r=>r.request().method()==='POST'&&/\/api\/v2\/ai\/agent\/conversations\/[^/]+\/runs$/.test(r.url()));await send(page,'agent-mcp');expect((await admission).status()).toBe(409);
 expect((await stats(page)).models.length).toBe(before.models.length);expect((await stats(page)).calls.length).toBe(before.calls.length);
 await page.getByRole('button',{name:'New Agent conversation',exact:true}).click();await page.getByRole('button',{name:/Discover.*Agent fixture MCP/}).click();await page.getByRole('checkbox',{name:/echo/}).check();await send(page,'agent-mcp');
 await expect(page.getByTestId('agent-approval')).toContainText('Agent replacement MCP');await expect(page.getByTestId('agent-approval')).toContainText(model+'/mcp/');await page.getByRole('button',{name:'Approve tool call',exact:true}).click();await expect(page.getByTestId('agent-run-state')).toContainText('completed');
 const after=await stats(page);expect(after.calls.length).toBe(before.calls.length+1);expect(after.calls.at(-1).path).toBe('/mcp/');expect(after.calls.at(-1).authorized).toBe(true);
});
