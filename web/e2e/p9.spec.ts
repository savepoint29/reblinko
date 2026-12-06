import './cdn-proxy'
import { expect, test } from '@playwright/test'
const base = process.env.BLINKO_E2E_BASE_URL ?? 'http://127.0.0.1:33082'
const name = process.env.BLINKO_E2E_USER ?? 'p9-admin'
const password = process.env.BLINKO_E2E_PASSWORD ?? 'p9-fixture-password'
test.beforeEach(async ({ page }) => {
  await page.route(/\/(api\/trpc|v1)\//, route => route.abort('failed'))
})
async function login(page: any) {
  await page.goto(base)
  await page.getByTestId('auth-name').fill(name)
  await page.getByTestId('auth-password').fill(password)
  await page.getByTestId('auth-submit').click()
  await expect(page.getByTestId('nav-blinko')).toBeVisible()
}
async function headers(request: any) {
  const response = await request.post(base + '/api/v2/auth/login', { data: { name, password } })
  expect(response.ok()).toBeTruthy()
  return { authorization: 'Bearer ' + (await response.json()).token }
}
test('native resource search selects an unattached file and atomically links its real bytes', async ({ page, request }) => {
  const auth = await headers(request)
  const stamp = Date.now()
  const filename = `p9-resource-${stamp}.txt`
  const response = await request.post(base + '/api/v2/resources?name=' + filename + '&type=text%2Fplain', { headers: { ...auth, 'content-type': 'application/octet-stream' }, data: Buffer.from('P9 resource bytes') })
  expect(response.ok()).toBeTruthy()
  const file = await response.json()
  await login(page)
  const editor = page.getByTestId('blinko-editor-create')
  const editable = editor.locator('[contenteditable="true"]:visible').first()
  await expect(editable).toBeVisible({ timeout: 45_000 })
  await editable.fill('P9 resource note ' + stamp)
  await editor.getByTestId('editor-resource-reference-button').click()
  const popover = page.getByTestId('editor-resource-popover')
  await popover.getByPlaceholder('Search resources').fill(filename)
  await popover.getByRole('button').filter({ hasText: filename }).click()
  await expect(editor.getByTestId('editor-attachments')).toContainText(filename)
  const saved = page.waitForResponse(r => r.url().endsWith('/api/v2/notes') && r.request().method() === 'POST')
  await editor.getByTestId('editor-send').click()
  const note = await (await saved).json()
  const detail = await (await request.get(base + `/api/v2/notes/${note.id}/detail`, { headers: auth })).json()
  expect(detail.attachments.map((a: any) => a.id)).toContain(file.id)
  const content = await request.get(base + `/api/v2/resources/${file.id}/content`, { headers: auth })
  expect(await content.text()).toBe('P9 resource bytes')
})
test('native public page enforces password and stops exposing content after cancellation', async ({ page, request }) => {
  const auth = await headers(request)
  const marker = 'P9 protected public ' + Date.now()
  const note = await (await request.post(base + '/api/v2/notes', { headers: auth, data: { content: marker } })).json()
  const shared = await (await request.post(base + `/api/v2/notes/${note.id}/share`, { headers: auth, data: { password: 'p9-share-password' } })).json()
  await page.goto(base + '/share/' + shared.share_encrypted_url)
  await expect(page.getByRole('heading', { name: 'Protected note' })).toBeVisible()
  await expect(page.locator('.public-note-card')).toHaveCount(0)
  await page.getByPlaceholder('Share password').fill('wrong-password')
  await page.getByRole('button', { name: 'Open', exact: true }).click()
  await expect(page.locator('.public-note-card')).toHaveCount(0)
  await page.getByPlaceholder('Share password').fill('p9-share-password')
  await page.getByRole('button', { name: 'Open', exact: true }).click()
  await expect(page.locator('.public-note-card')).toContainText(marker)
  const cancelled = await request.post(base + `/api/v2/notes/${note.id}/share`, { headers: auth, data: { is_cancel: true } })
  expect(cancelled.ok()).toBeTruthy()
  await page.reload()
  await expect(page.locator('.public-note-card')).toHaveCount(0)
  await expect(page.getByText('Shared note unavailable.')).toBeVisible()
})
