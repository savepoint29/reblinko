import { test, expect } from '@playwright/test';
const base = process.env.BLINKO_E2E_BASE_URL || 'http://127.0.0.1:33095';
const name = process.env.BLINKO_E2E_USER || 'p95-admin';
const password = process.env.BLINKO_E2E_PASSWORD || 'p95-local-browser-fixture';
async function signIn(page: import('@playwright/test').Page) {
  await page.goto(base + '/signin?lng=zh');
  await page.locator('input[name="用户名"]').fill(name);
  await page.locator('input[name="password"]').fill(password);
  await page.getByRole('button', { name: '登录', exact: true }).click();
  await expect(page).toHaveURL(/\/$/);
}
test('original analytics displays actual native statistics and supports month changes', async ({ page, request }) => {
  const errors: string[] = [], calls: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  page.on('request', req => { if (req.url().includes('/api/')) calls.push(req.url()) });
  await page.route('**/api/trpc/**', route => route.abort());
  const login = await request.post(base + '/api/v2/auth/login', { data: { name, password } });
  expect(login.ok()).toBeTruthy();
  const { token } = await login.json();
  const month = new Date().toISOString().slice(0, 7);
  const actual = await request.get(base + '/api/v2/analytics/monthly?month=' + month, { headers: { Authorization: 'Bearer ' + token } });
  expect(actual.ok()).toBeTruthy();
  const stats = await actual.json();
  await signIn(page);
  await page.goto(base + '/analytics?lng=zh');
  const countCard = page.getByText('笔记数', { exact: true }).locator('..').locator('..');
  await expect(countCard.getByText(String(stats.note_count), { exact: true })).toBeVisible();
  await expect(page.locator('canvas').first()).toBeVisible();
  await page.getByRole('button', { name: month }).click();
  const previous = new Date(); previous.setUTCMonth(previous.getUTCMonth() - 1, 1);
  const previousMonth = previous.toISOString().slice(0, 7);
  const response = page.waitForResponse(res => res.url().includes('/api/v2/analytics/monthly?month=' + previousMonth));
  await page.getByRole('menuitemradio', { name: previousMonth }).click();
  expect((await response).ok()).toBeTruthy();
  expect(calls.some(url => url.includes('/api/v2/analytics/daily'))).toBeTruthy();
  expect(calls.some(url => /\/api\/(trpc|auth)\//.test(url))).toBeFalsy();
  expect(errors).toEqual([]);
});
test('analytics failed native query shows retry instead of fabricated zero counts', async ({ page }) => {
  await signIn(page);
  let failed = false;
  await page.route('**/api/v2/analytics/monthly?*', route => {
    if (!failed) { failed = true; return route.abort() }
    return route.continue();
  });
  await page.goto(base + '/analytics?lng=zh');
  await expect(page.getByRole('alert')).toBeVisible();
  await expect(page.getByText('笔记数', { exact: true })).toHaveCount(0);
  await page.getByRole('button', { name: '重试', exact: true }).click();
  await expect(page.getByText('笔记数', { exact: true })).toBeVisible();
  await expect(page.getByRole('alert')).toHaveCount(0);
});
