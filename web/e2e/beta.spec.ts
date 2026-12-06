import { expect, test } from '@playwright/test'
const base = process.env.BLINKO_E2E_BASE_URL ?? 'http://127.0.0.1:33083'
const name = process.env.BLINKO_E2E_USER ?? 'p9-admin'
const password = process.env.BLINKO_E2E_PASSWORD ?? 'p9-fixture-password'
test('editor starts without external networks and administrator sees worker state', async ({ page, request }) => {
  const external: string[] = []
  await page.route('**/*', route => {
    if (!route.request().url().startsWith(base + '/')) { external.push(route.request().url()); return route.abort() }
    if (/\/(api\/trpc|v1)\//.test(route.request().url())) return route.abort()
    return route.continue()
  })
  const login = await request.post(base + '/api/v2/auth/login', { data: { name, password } })
  expect(login.ok()).toBeTruthy()
  const headers = { authorization: 'Bearer ' + (await login.json()).token }
  const marker = 'Offline pinned marker ' + Date.now()
  const created = await request.post(base + '/api/v2/notes', { headers, data: { content: marker, note_type: 0 } })
  expect(created.status()).toBe(201)
  const note = await created.json()
  expect((await request.patch(base + '/api/v2/notes/' + note.id, { headers, data: { is_top: true } })).ok()).toBeTruthy()
  await page.goto(base)
  await page.getByTestId('auth-name').fill(name)
  await page.getByTestId('auth-password').fill(password)
  await page.getByTestId('auth-submit').click()
  const editable = page.getByTestId('blinko-editor-create').locator('[contenteditable="true"]:visible').first()
  await expect(editable).toBeVisible({ timeout: 15000 })
  await editable.fill('Offline editor startup')
  await expect(page.locator('article.blinko-card').filter({ hasText: marker }).getByRole('img', { name: 'Pinned' })).toBeVisible()
  expect(external.some(url => url.includes('vditor'))).toBe(false)
  await page.getByRole('button', { name: 'Settings', exact: true }).click()
  const jobs = page.getByRole('region', { name: 'Worker jobs' })
  await expect(jobs.getByRole('status')).toContainText('dead:')
  await expect(jobs).not.toContainText('private-credential')
})
