import { test } from '@playwright/test'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
const run = promisify(execFile)
test.beforeEach(async ({ page }) => {
  if (process.env.BLINKO_E2E_CDN_PROXY !== 'curl') return
  await page.route(/^https:\/\/(unpkg\.com|api\.iconify\.design|api\.simplesvg\.com|api\.unisvg\.com)\//, async route => {
    try {
      const { stdout } = await run('curl', ['--fail', '--silent', '--show-error', '--location', '--max-time', '30', route.request().url()], { encoding: 'buffer', maxBuffer: 16 * 1024 * 1024 })
      await route.fulfill({ status: 200, body: stdout, contentType: route.request().url().includes('/dist/') ? 'application/javascript' : 'application/json' })
    } catch {
      await route.abort('failed')
    }
  })
})
