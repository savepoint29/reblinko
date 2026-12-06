import { defineConfig } from '@playwright/test';
export default defineConfig({
  testDir: './e2e', workers: 1, timeout: 90_000, expect: { timeout: 15_000 },
  use: { headless: true, permissions: ['clipboard-read', 'clipboard-write'],
    launchOptions: { executablePath: process.env.BLINKO_CHROMIUM_PATH,
      args: ['--no-sandbox', '--disable-dev-shm-usage'] } },
  reporter: 'list',
});
