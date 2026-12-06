import { test, expect, Page } from '@playwright/test';
const base=process.env.BLINKO_E2E_BASE_URL!;
const model=process.env.BLINKO_E2E_AGENT_MODEL_URL!;
async function enter(page:Page) {
 await page.goto(base+'/signin');await page.locator('input').first().fill('ai-native-admin');await page.locator('input[name="password"]').fill('fixture-password');await page.locator('form button').last().click();await expect(page).toHaveURL(base+'/');
 await page.goto(base+'/ai');await page.getByRole('button',{name:'Agent',exact:true}).click();await expect(page.getByTestId('native-agent-workspace')).toBeVisible();
 await page.getByRole('button',{name:'New Agent conversation',exact:true}).click();
 await page.getByLabel('Agent timezone',{exact:true}).fill('UTC');
}
async function send(page:Page,text:string){await page.getByLabel('Agent message',{exact:true}).fill(text);await page.getByRole('button',{name:'Send Agent message',exact:true}).click();}
async function stats(page:Page){return (await page.request.get(model+'/stats')).json();}
test('complete range coverage is visible with real source links and owner isolation',async({page})=>{
 await enter(page);await send(page,'insight-summary 2024');await expect(page.getByTestId('agent-run-state')).toContainText('completed');
 const card=page.getByTestId('range-insight-result');await expect(card).toContainText('3 / 3');await expect(card).toContainText('UTC');await expect(card).toContainText('2024-01-01');await expect(card.locator('a')).toHaveCount(3);await expect(page.getByTestId('agent-steps')).not.toContainText('Other owner secret');
});
test('exact statistics show zero months and dated snapshot',async({page})=>{
 await enter(page);await send(page,'insight-stats 2024');await expect(page.getByTestId('agent-run-state')).toContainText('completed');
 const card=page.getByTestId('range-insight-result');await expect(card).toContainText('Notes: 3');await expect(card).toContainText('Active days: 2');await expect(card).toContainText('2024-02');await expect(card.getByRole('row').filter({hasText:'2024-02'})).toContainText('0');await expect(card).toContainText('Snapshot');
});
test('overflow ends after one request and empty data shows zero coverage',async({page})=>{
 await enter(page);const before=(await stats(page)).models.length;await send(page,'insight-summary overflow');await expect(page.getByTestId('agent-run-state')).toContainText('failed');await expect(page.getByRole('alert')).toContainText(/shorter|narrow/i);expect((await stats(page)).models.length).toBe(before+1);
 await page.getByRole('button',{name:'New Agent conversation',exact:true}).click();await send(page,'insight-summary empty');await expect(page.getByTestId('agent-run-state')).toContainText('completed');await expect(page.getByTestId('range-insight-result')).toContainText('0 / 0');
});
test('question allows choices and free text then continues without write approval',async({page})=>{
 await enter(page);await send(page,'insight-ask');const card=page.getByTestId('agent-question');await expect(card).toContainText('Which year');await expect(card.getByRole('button',{name:'2024',exact:true})).toBeVisible();await card.getByLabel('Answer Agent question',{exact:true}).fill('2024, focus on work');await card.getByRole('button',{name:'Submit answer',exact:true}).click();await expect(page.getByTestId('agent-run-state')).toContainText('completed');await expect(page.getByTestId('agent-messages')).toContainText('Clarification received.');await expect(page.getByTestId('agent-approval')).toHaveCount(0);
});
test('stopping or refreshing a question never resumes paid execution',async({page})=>{
 await enter(page);await send(page,'insight-ask stop');await expect(page.getByTestId('agent-question')).toBeVisible();const before=(await stats(page)).models.length;await page.getByRole('button',{name:'Stop Agent run',exact:true}).click();await expect(page.getByTestId('agent-run-state')).not.toContainText('running');await expect(page.getByRole('button',{name:'Submit answer',exact:true})).toHaveCount(0);await page.reload();await expect(page.getByTestId('native-agent-workspace')).toBeVisible();expect((await stats(page)).models.length).toBe(before);
});

test('refresh while awaiting an answer only observes cancellation and never resumes',async({page})=>{
 await enter(page);await send(page,'insight-ask refresh');await expect(page.getByTestId('agent-question')).toBeVisible();const before=(await stats(page)).models.length;
 await page.reload();await expect(page.getByTestId('native-agent-workspace')).toBeVisible();await expect(page.getByTestId('agent-run-state')).toHaveText(/cancelled|interrupted/);await expect(page.getByRole('button',{name:'Submit answer',exact:true})).toHaveCount(0);expect((await stats(page)).models.length).toBe(before);
});
test('a held committed answer cannot restore the previous account',async({page})=>{
 await enter(page);await send(page,'insight-ask account');await expect(page.getByTestId('agent-question')).toBeVisible();
 let release!:()=>void,entered!:()=>void;const gate=new Promise<void>(r=>release=r),ready=new Promise<void>(r=>entered=r);
 await page.route('**/api/v2/ai/agent/steps/*/answer',async route=>{const response=await route.fetch();entered();await gate;try{await route.fulfill({response});}catch{}});
 try {
  await page.getByLabel('Answer Agent question',{exact:true}).fill('2024');await page.getByRole('button',{name:'Submit answer',exact:true}).click();await ready;
  await page.getByText('ai-native-admin',{exact:true}).first().dispatchEvent('click');await page.getByRole('menuitem',{name:/log.?out|退出登录/i}).click();await expect(page).toHaveURL(/\/signin/);
  await page.locator('input').first().fill('ai-native-user');await page.locator('input[name="password"]').fill('fixture-password');await page.locator('form button').last().click();await expect(page).toHaveURL(base+'/');release();
  await page.goto(base+'/ai');await page.getByRole('button',{name:'Agent',exact:true}).click();await expect(page.getByTestId('native-agent-workspace')).toBeVisible();
  await expect.poll(async()=>page.evaluate(()=>{const s=(window as any).store.instance.NativeAgentStore;return s.steps.length===0&&s.messages.length===0&&s.run===null&&s.answering.length===0;})).toBe(true);await expect(page.getByTestId('agent-question')).toHaveCount(0);
 }finally{release();}
});
