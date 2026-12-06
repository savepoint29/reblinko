import { test } from '@playwright/test'
// Fixtures may exercise compatibility through the request context; bundled pages
// must never fall back to the retired frontend transports.
test.beforeEach(async ({ page }) => {
  await page.route(/\/(api\/trpc|v1)\//, route => route.abort('failed'))
})
