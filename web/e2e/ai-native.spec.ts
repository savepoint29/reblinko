import { test, expect, Page } from '@playwright/test';
test.use({
  actionTimeout: 10000,
  navigationTimeout: 20000
});
const base = process.env.BLINKO_E2E_BASE_URL!;
const model = process.env.BLINKO_E2E_AI_MODEL_URL!;
async function login(page: Page, name = 'ai-native-admin') {
  await page.goto(base + '/signin');
  await page.locator('input').first().fill(name);
  await page.locator('input[name="password"]').fill('fixture-password');
  await page.locator('form button').last().click();
  await expect(page).toHaveURL(base + '/');
}
async function settings(page: Page) {
  await page.goto(base + '/settings');
  await page.getByText('AI / Models', {
    exact: true
  }).click();
  await expect(page.getByRole('heading', {
    name: 'AI configuration',
    exact: true
  })).toBeVisible();
}
test('original AI settings, persistent conversations, writing and citations', async ({
  page
}) => {
  test.setTimeout(150000);
  const legacy: string[] = [];
  page.on('request', r => {
    if (r.url().includes('/api/trpc')) legacy.push(r.url());
  });
  await login(page);
  await settings(page);
  await page.getByLabel('AI enabled', {
    exact: true
  }).check();
  await page.getByLabel('AI API base URL', {
    exact: true
  }).fill(model);
  await page.getByLabel('AI model', {
    exact: true
  }).fill('ai-native-model');
  await page.getByLabel('AI API key', {
    exact: true
  }).fill('ai-native-fixture-key');
  await page.getByRole('button', {
    name: 'Save AI configuration',
    exact: true
  }).click();
  await expect(page.getByRole('status').filter({
    hasText: 'AI configuration saved'
  })).toBeVisible();
  await expect(page.getByLabel('AI API key', {
    exact: true
  })).toHaveValue('');
  await page.getByRole('button', {
    name: 'Test AI connection',
    exact: true
  }).click();
  await expect(page.getByRole('status').filter({
    hasText: 'AI connection successful'
  })).toBeVisible();
  await page.getByLabel('Enable note retrieval', {
    exact: true
  }).check();
  await page.getByLabel('Embedding API base URL', {
    exact: true
  }).fill(model);
  await page.getByLabel('Embedding model', {
    exact: true
  }).fill('ai-native-embedding');
  await page.getByLabel('Embedding dimensions', {
    exact: true
  }).fill('2');
  await page.getByRole('button', {
    name: 'Save embedding settings',
    exact: true
  }).click();
  await expect(page.getByTestId('rag-settings')).toContainText('Embedding settings saved');
  await page.getByRole('button', {
    name: 'Preview rebuild',
    exact: true
  }).click();
  await page.getByRole('button', {
    name: 'Confirm index rebuild',
    exact: true
  }).click();
  await expect(page.getByTestId('rag-settings')).toContainText('Indexed notes: 1 / 1', {
    timeout: 30000
  });
  await page.goto(base + '/ai');
  await expect(page.getByRole('heading', {
    name: 'AI assistant',
    exact: true
  })).toBeVisible();
  await page.getByLabel('AI message', {
    exact: true
  }).fill('first remembered question');
  await page.getByRole('button', {
    name: 'Send AI message',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-messages')).toContainText('Edited writing text');
  await expect(page.getByTestId('ai-run-state')).toContainText('completed');
  await page.reload();
  await page.getByRole('button', {
    name: 'first remembered question',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-messages')).toContainText('first remembered question');
  await expect(page.getByTestId('ai-messages')).toContainText('Edited writing text');
  await page.getByRole('button', {
    name: 'Rename conversation',
    exact: true
  }).first().click();
  await page.getByLabel('Conversation title', {
    exact: true
  }).fill('Remembered conversation');
  await page.getByRole('button', {
    name: 'Save conversation title',
    exact: true
  }).click();
  await expect(page.getByRole('button', {
    name: 'Remembered conversation',
    exact: true
  })).toBeVisible();
  await page.getByLabel('AI message', {
    exact: true
  }).fill('slow request');
  await page.getByRole('button', {
    name: 'Send AI message',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-messages')).toContainText('Partial response');
  await page.getByRole('button', {
    name: 'Stop generation',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-run-state')).toContainText('cancelled');
  await page.reload();
  await page.getByRole('button', {
    name: 'Remembered conversation',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-messages')).toContainText('cancelled');
  await page.getByRole('button', {
    name: 'New conversation',
    exact: true
  }).click();
  await expect(page.getByLabel('AI message', {
    exact: true
  })).toHaveValue('');
  await page.getByRole('button', {
    name: 'Ask notes',
    exact: true
  }).click();
  await page.getByLabel('AI message', {
    exact: true
  }).fill('Find my notebook');
  await page.getByRole('button', {
    name: 'Send AI message',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-run-state')).toContainText('completed');
  const source = page.getByRole('button', {
    name: /^N[0-9]+:C[0-9]+$/
  }).first();
  await expect(source).toBeVisible();
  await source.click();
  await expect(page).toHaveURL(/\/detail\?id=/);
  await expect(page.locator('body')).toContainText('AI notebook test content');
  await page.goto(base + '/');
  await page.getByRole('button', {
    name: 'AI writing',
    exact: true
  }).first().click();
  await page.getByLabel('AI source text', {
    exact: true
  }).fill('Text for preview');
  await page.getByRole('button', {
    name: 'Generate writing preview',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-writing-preview')).toContainText('Edited writing text');
  await expect(page.getByRole('button', {
    name: 'Apply writing preview',
    exact: true
  })).toBeEnabled();
  await page.getByRole('button', {
    name: 'Apply writing preview',
    exact: true
  }).click();
  await expect(page.locator('.vditor-ir').first()).toContainText('Edited writing text');
  await page.getByRole('button', {
    name: 'AI writing',
    exact: true
  }).first().click();
  await page.getByLabel('AI writing action', {
    exact: true
  }).selectOption('summarize');
  await page.getByRole('button', {
    name: 'Generate writing preview',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-writing-preview')).toContainText('Summary of source text');
  await page.getByRole('button', {
    name: 'Discard',
    exact: true
  }).click();
  await page.getByRole('button',{name:'AI writing',exact:true}).first().click();
  await page.getByLabel('AI writing action',{exact:true}).selectOption('rewrite');
  await page.getByRole('button',{name:'Generate writing preview',exact:true}).click();
  await expect(page.getByRole('button',{name:'Apply writing preview',exact:true})).toBeEnabled();
  await page.locator('.vditor-ir [contenteditable="true"]').first().evaluate(el=>{el.innerHTML='<p>Editor changed after preview</p>';el.dispatchEvent(new Event('input',{bubbles:true}));});
  await page.getByRole('button',{name:'Apply writing preview',exact:true}).click();
  await expect(page.getByRole('alert')).toContainText('Editor changed');
  await expect(page.locator('.vditor-ir').first()).toContainText('Editor changed after preview');
  await page.getByRole('button',{name:'Discard',exact:true}).click();
  await page.goto(base + '/ai');
  page.once('dialog', d => void d.accept());
  const row = page.getByRole('button', {
    name: 'Find my notebook',
    exact: true
  }).locator('..');
  await row.getByRole('button', {
    name: 'Delete conversation',
    exact: true
  }).click();
  await expect(page.getByRole('button', {
    name: 'Find my notebook',
    exact: true
  })).toHaveCount(0);
  expect(legacy).toEqual([]);
});
test('ordinary user isolation, unsupported routes and mobile original AI', async ({
  page
}) => {
  await page.setViewportSize({
    width: 390,
    height: 844
  });
  await login(page, 'ai-native-user');
  await page.goto(base + '/ai');
  await expect(page.getByRole('heading', {
    name: 'AI assistant',
    exact: true
  })).toBeVisible();
  await expect(page.getByRole('button', {
    name: 'Remembered conversation',
    exact: true
  })).toHaveCount(0);
  await page.goto(base + '/quicktool');
  await expect(page.getByRole('status')).toContainText('暂未开放');
  await page.goto(base + '/ai-share/1');
  await expect(page.getByRole('status')).toContainText('暂未开放');
  await page.goto(base + '/settings');
  await expect(page.getByText('AI / Models', {
    exact: true
  })).toHaveCount(0);
  await expect(page.getByLabel('AI API key', {
    exact: true
  })).toHaveCount(0);
});
test('stop while request is pending leaves no stuck run', async ({
  page
}) => {
  await login(page);
  const token = await page.evaluate(() => JSON.parse(localStorage.getItem('blinkoToken')!).token);
  await page.request.put(base + '/api/v2/ai/config', {
    headers: {
      authorization: 'Bearer ' + token
    },
    data: {
      enabled: true,
      protocol: 'openai-compatible',
      base_url: model,
      model: 'ai-native-model',
      api_key: '',
      timeout_ms: 5000
    }
  });
  await page.goto(base + '/ai');
  let release!: () => void;
  let reached!: () => void;
  const hold = new Promise<void>(r => release = r);
  const entered = new Promise<void>(r => reached = r);
  let intercepted = false;
  let createCalls = 0;
  await page.route('**/api/v2/ai/conversations/*/runs', async route => {
    createCalls++;
    if (intercepted) {
      await route.continue();
      return;
    }
    intercepted = true;
    const response = await route.fetch();
    reached();
    await hold;
    await route.fulfill({
      response
    });
  });
  await page.getByLabel('AI message', {
    exact: true
  }).fill('pending cancellation');
  await page.getByRole('button', {
    name: 'Send AI message',
    exact: true
  }).click();
  await entered;
  await page.getByRole('button', {
    name: 'Stop generation',
    exact: true
  }).click();
  release();
  await expect.poll(() => createCalls).toBe(1);
  await expect(page.getByTestId('ai-run-state')).toContainText('cancelled', {
    timeout: 6000
  });
  await page.getByLabel('AI message', {
    exact: true
  }).fill('after cancellation');
  await page.getByRole('button', {
    name: 'Send AI message',
    exact: true
  }).click();
  await expect(page.getByTestId('ai-run-state')).toContainText('completed');
});

test('history selection reconciles a running pair beyond the first page without claiming', async ({ page }) => {
  await login(page);
  const token = await page.evaluate(() => JSON.parse(localStorage.getItem('blinkoToken')!).token);
  const headers = {authorization: 'Bearer '+token};
  const c = await (await page.request.post(base+'/api/v2/ai/conversations', {headers,data:{mode:'chat',title:'Long active history'}})).json();
  const run = await (await page.request.post(base+`/api/v2/ai/conversations/${c.id}/runs`, {headers,data:{run_id:crypto.randomUUID(),text:'active last turn',expected_version:c.version,parameters:{}}})).json();
  const latest = await (await page.request.get(base+`/api/v2/ai/conversations/${c.id}/messages`,{headers})).json();
  let claims = 0;
  page.on('request', r => {if(r.url().endsWith('/stream')) claims++;});
  await page.route(`**/api/v2/ai/conversations/${c.id}/messages?*`, async route => {
    if(new URL(route.request().url()).searchParams.has('cursor')) {
      const response = await page.request.get(base+`/api/v2/ai/conversations/${c.id}/messages`,{headers});
      return route.fulfill({json:await response.json()});
    }
    const items = Array.from({length:100},(_,i)=>({...latest.items[i%2],id:crypto.randomUUID(),run_id:crypto.randomUUID(),sequence:i+1,status:'completed',content:'completed historical message'}));
    await route.fulfill({json:{items,next_cursor:'fixture-latest'}});
  });
  await page.goto(base+'/ai');
  await page.getByRole('button',{name:'Long active history',exact:true}).click();
  await expect(page.getByTestId('ai-run-state')).toContainText('running');
  await expect(page.getByRole('button',{name:'Stop generation',exact:true})).toBeVisible();
  await page.getByRole('button',{name:'Stop generation',exact:true}).click();
  await expect(page.getByTestId('ai-run-state')).toContainText('cancelled');
  expect(claims).toBe(0);
  expect((await (await page.request.get(base+`/api/v2/ai/runs/${run.id}`,{headers})).json()).status).toBe('cancelled');
});

for (const returnFromSettings of [false, true]) test(`lost stream observes authoritative run${returnFromSettings ? ' after SPA return' : ''}`, async ({page}) => {
  await login(page);
  const token = await page.evaluate(() => JSON.parse(localStorage.getItem('blinkoToken')!).token);
  const headers = {authorization:'Bearer '+token};
  await page.goto(base+'/ai');
  let id = '';
  await page.route('**/api/v2/ai/runs/*/stream', async route => {
    id = route.request().url().split('/').at(-2)!;
    await route.abort('failed');
  });
  await page.getByLabel('AI message',{exact:true}).fill('lost transport reservation');
  await page.getByRole('button',{name:'Send AI message',exact:true}).click();
  await expect.poll(()=>id).not.toBe('');
  await expect(page.getByRole('alert')).toBeVisible();
  if(returnFromSettings) {
    await page.getByRole('button',{name:'AI settings',exact:true}).click();
    await expect(page.getByTestId('native-ai-workspace')).toHaveCount(0);
  } else await expect(page.getByRole('button',{name:'Stop generation',exact:true})).toBeVisible();
  await page.request.post(base+`/api/v2/ai/runs/${id}/cancel`,{headers});
  if(returnFromSettings) await page.locator('a[href="/ai"]').first().dispatchEvent('click');
  await expect(page.getByTestId('ai-run-state')).toContainText('cancelled',{timeout:6000});
});
