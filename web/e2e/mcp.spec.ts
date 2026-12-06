import './native-only'
import './cdn-proxy'
import { test, expect } from '@playwright/test'
const baseUrl=process.env.BLINKO_E2E_BASE_URL ?? 'http://127.0.0.1:33069'
test.beforeEach(async ({ page }) => {
  await page.goto(baseUrl)
  await page.getByTestId('auth-name').fill('docker-alpha-admin')
  await page.getByTestId('auth-password').fill('docker-alpha-password')
  await page.getByTestId('auth-submit').click()
  await expect(page.locator('.blinko-shell')).toBeVisible()
})
test('MCP connection details expose real status and copy endpoint without exposing credentials',async ({page})=>{
  await page.getByRole('button',{name:'Settings',exact:true}).click()
  const panel=page.getByRole('region',{name:'MCP server'})
  await expect(panel.getByLabel('MCP endpoint')).toHaveValue(baseUrl+'/api/mcp')
  await expect(panel).toContainText('searchBlinko, upsertBlinko, updateBlinko, deleteBlinko, createComment')
  await expect(panel).toContainText('recycle bin')
  await expect(panel).toContainText('not available yet')
  const token=await page.evaluate(()=>localStorage.getItem('blinko-rust-token'))
  expect(token).toBeTruthy(); expect(await panel.innerText()).not.toContain(token!)
  await panel.getByRole('button',{name:'Copy endpoint',exact:true}).click()
  await expect(panel.getByRole('button',{name:'Endpoint copied',exact:true})).toBeVisible()
  expect(await page.evaluate(()=>navigator.clipboard.readText())).toBe(baseUrl+'/api/mcp')
})
test('MCP settings fit a narrow mobile screen',async ({page})=>{
  await page.setViewportSize({width:390,height:844})
  await page.locator(".mobile-menu").click()
  await page.getByRole('button',{name:'Settings',exact:true}).click()
  await expect(page.getByLabel('MCP endpoint')).toHaveValue(baseUrl+'/api/mcp')
  expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true)
  const panel=page.getByRole('region',{name:'MCP server'})
  expect(await panel.evaluate(el=>el.scrollWidth<=el.clientWidth)).toBe(true)
})

test('MCP status failure offers retry and then loads the real endpoint',async ({page})=>{
  let failed=false
  await page.route('**/api/v2/mcp/status',async route=>{
    if(!failed){failed=true;await route.fulfill({status:503,contentType:'application/json',body:'{"error":"fixture unavailable"}'})}
    else await route.continue()
  })
  await page.getByRole('button',{name:'Settings',exact:true}).click()
  await expect(page.getByRole('alert')).toContainText('Could not load MCP status')
  await page.getByRole('button',{name:'Retry',exact:true}).click()
  await expect(page.getByLabel('MCP endpoint')).toHaveValue(baseUrl+'/api/mcp')
})
