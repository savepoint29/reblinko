import './native-only'
import { test, expect } from '@playwright/test'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
const run = promisify(execFile)
const baseUrl = process.env.BLINKO_E2E_BASE_URL ?? 'http://127.0.0.1:33067'
test.skip(process.env.BLINKO_E2E_AI !== 'mock', 'Isolated local RAG fixture only')
test.beforeEach(async ({ page }) => {
  if (process.env.BLINKO_E2E_CDN_PROXY === 'curl') await page.route(/^https:\/\/(unpkg\.com|api\.iconify\.design|api\.simplesvg\.com|api\.unisvg\.com)\//, async route => {
    const { stdout } = await run('curl', ['--fail', '--silent', '--show-error', '--location', '--max-time', '30', route.request().url()], { encoding: 'buffer', maxBuffer: 16 * 1024 * 1024 })
    await route.fulfill({ status: 200, body: stdout, contentType: route.request().url().includes('/dist/') ? 'application/javascript' : 'application/json' })
  })
  await page.goto(baseUrl);await page.getByTestId('auth-name').fill('docker-alpha-admin');await page.getByTestId('auth-password').fill('docker-alpha-password');await page.getByTestId('auth-submit').click();await expect(page.locator('.blinko-shell')).toBeVisible();await page.getByTestId('nav-ai').click()
})
test('independent embedding settings preview costs before rebuilding', async ({ page }) => {
  await page.getByRole('button',{name:'AI settings',exact:true}).click();const settings=page.getByTestId('rag-settings');await expect(settings.getByLabel('Embedding model',{exact:true})).toBeVisible()
  await settings.getByLabel('Embedding model',{exact:true}).fill('p7-browser-model');await settings.getByLabel('Embedding dimensions',{exact:true}).fill('2');await settings.getByRole('button',{name:'Save embedding settings',exact:true}).click();await expect(settings).toContainText('Embedding settings saved')
  await settings.getByRole('button',{name:'Preview rebuild',exact:true}).click();await expect(settings.getByTestId('rag-rebuild-preview')).toContainText('Provider charges may apply');await expect(settings.getByTestId('rag-rebuild-preview')).toContainText('p7-browser-model')
  await settings.getByRole('button',{name:'Confirm index rebuild',exact:true}).click();await expect(settings).toContainText('Active model: p7-browser-model',{timeout:30000});await expect(settings.getByTestId('rag-rebuild-preview')).toHaveCount(0)
})
test('retrieves cited sources and opens the authoritative source note', async ({ page }) => {
  await page.getByRole('tab',{name:'Ask notes',exact:true}).click();await page.getByLabel('Question about your notes').fill('P7 local evidence');await page.getByRole('button',{name:'Ask your notes',exact:true}).click();const result=page.getByTestId('rag-result');await expect(result).toBeVisible();await expect(result).not.toContainText('P7 private secret');const source=result.getByRole('button',{name:/Open source/}).first();await expect(source).toBeVisible();await source.click();await expect(page.getByTestId('blinko-editor-edit')).toBeVisible();await expect(page.getByText(/Edit · #/)).toBeVisible()
})
test('stop restores input and ignores cancelled result', async ({ page }) => {
  await page.getByRole('tab',{name:'Ask notes',exact:true}).click();await page.getByLabel('Question about your notes').fill('slow request');await page.getByRole('button',{name:'Ask your notes',exact:true}).click();await expect(page.getByRole('button',{name:'Stop retrieval',exact:true})).toBeVisible();await page.getByRole('button',{name:'Stop retrieval',exact:true}).click();await expect(page.getByLabel('Question about your notes')).toBeEnabled();await expect(page.getByTestId('rag-result')).toHaveCount(0)
})
test('mobile note questions and source excerpts fit viewport', async ({ page }) => {
  await page.setViewportSize({width:390,height:844});await page.getByRole('tab',{name:'Ask notes',exact:true}).click();await page.getByLabel('Question about your notes').fill('P7 local evidence');await page.getByRole('button',{name:'Ask your notes',exact:true}).click();await expect(page.getByTestId('rag-result')).toBeVisible();expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true)
})
