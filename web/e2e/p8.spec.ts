import './native-only'
import './cdn-proxy'
import { test, expect } from '@playwright/test'
const base=process.env.BLINKO_E2E_BASE_URL ?? 'http://127.0.0.1:33070'
const name=process.env.BLINKO_E2E_USER ?? 'p8-admin'
const password=process.env.BLINKO_E2E_PASSWORD ?? 'p8-fixture-password'
test.beforeEach(async({page})=>{
 await page.goto(base)
 await page.getByTestId('auth-name').fill(name)
 await page.getByTestId('auth-password').fill(password)
 await page.getByTestId('auth-submit').click()
 await expect(page.locator('.blinko-shell')).toBeVisible()
 await page.getByRole('button',{name:'Settings',exact:true}).click()
})
test('remote connection persists private credential, discovers SDK tools and requires approval before manual/AI execution',async({page})=>{
 const panel=page.getByRole('region',{name:'Remote MCP client'})
 await panel.getByLabel('Remote MCP name').fill('Browser connection '+Date.now())
 await panel.getByLabel('Remote MCP URL').fill('http://127.0.0.1:19080/mcp')
 await panel.getByLabel('Remote MCP token').fill('browser-private-token')
 await panel.getByRole('button',{name:'Save connection',exact:true}).click()
 await expect(panel.getByLabel('Remote MCP token')).toHaveValue('')
 await expect(panel.getByLabel('Remote MCP token')).toHaveAttribute('placeholder','Saved token retained when blank')
 expect(await panel.innerText()).not.toContain('browser-private-token')
 await panel.getByRole('button',{name:'Test connection and discover tools'}).click()
 await expect(panel.getByLabel('Approve echo')).toBeVisible()
 await expect(panel.getByRole('button',{name:'Run approved tool',exact:true})).toBeDisabled()
 await panel.getByLabel('Approve echo').check()
 await panel.getByLabel('Remote tool arguments').fill('{"text":"browser manual marker"}')
 await panel.getByRole('button',{name:'Run approved tool',exact:true}).click()
 await expect(panel.getByRole('status')).toContainText('browser manual marker')
 await panel.getByLabel('MCP AI prompt').fill('Use echo and report its result')
 await panel.getByRole('button',{name:'Run AI with approved tools'}).click()
 await expect(panel.getByRole('status')).toContainText('Verified remote tool result')
 page.once('dialog',dialog=>dialog.accept())
 await panel.getByRole('button',{name:'Delete connection',exact:true}).click()
 await expect(panel.getByRole('button',{name:'Test connection and discover tools'})).toHaveCount(0)
})
test('notes import/export reports real progress and downloads versioned notes JSON',async({page})=>{
 const panel=page.getByRole('region',{name:'Data operations'})
 await expect(panel).toContainText('Attachments, comments, references')
 page.once('dialog',dialog=>dialog.accept())
 const marker='P8 browser imported '+Date.now()
 const imported=page.waitForResponse(r=>r.url().endsWith('/api/v2/operations/import')&&r.request().method()==='POST')
 await panel.getByLabel('Import notes JSON').setInputFiles({name:'notes.json',mimeType:'application/json',buffer:Buffer.from(JSON.stringify({format:'blinko-notes-v1',notes:[{content:marker+' #browser',type:2,is_top:true}]}))})
 const importId=(await (await imported).json()).id
 await expect(panel.getByTestId('operation-'+importId)).toContainText('succeeded',{timeout:15000})
 const exported=page.waitForResponse(r=>r.url().endsWith('/api/v2/operations/export')&&r.request().method()==='POST')
 await panel.getByRole('button',{name:'Export my notes JSON'}).click()
 const exportId=(await (await exported).json()).id
 const item=panel.getByTestId('operation-'+exportId)
 await expect(item).toContainText('succeeded',{timeout:15000})
 const downloaded=page.waitForEvent('download')
 await item.getByRole('button',{name:'Download export'}).click()
 const download=await downloaded
 const stream=await download.createReadStream();const bytes:Buffer[]=[];for await(const chunk of stream!)bytes.push(chunk)
 const data=JSON.parse(Buffer.concat(bytes).toString())
 expect(data.format).toBe('blinko-notes-v1')
 expect(data.notes.some((note:any)=>note.content.includes(marker)&&note.type===2)).toBe(true)
})
test('backup UI downloads an archive with verified manifest and database dump',async({page})=>{
 const panel=page.getByRole('region',{name:'Data operations'})
 page.once('dialog',dialog=>dialog.accept())
 const created=page.waitForResponse(r=>r.url().endsWith('/api/v2/operations/backup')&&r.request().method()==='POST')
 await panel.getByRole('button',{name:'Create instance backup'}).click()
 const backupId=(await (await created).json()).id
 const item=panel.getByTestId('operation-'+backupId)
 await expect(item).toContainText('succeeded',{timeout:30000})
 const downloaded=page.waitForEvent('download');await item.getByRole('button',{name:'Download backup'}).click()
 const download=await downloaded;expect(download.suggestedFilename()).toMatch(/\.zip$/)
 const stream=await download.createReadStream();const bytes:Buffer[]=[];for await(const chunk of stream!)bytes.push(chunk)
 const data=Buffer.concat(bytes);expect(data.subarray(0,2).toString()).toBe('PK');expect(data.includes(Buffer.from('manifest.json'))).toBe(true);expect(data.includes(Buffer.from('database.dump'))).toBe(true)
})
test('new settings remain usable on narrow screens',async({page})=>{
 await page.setViewportSize({width:390,height:844})
 const panel=page.getByRole('region',{name:'Remote MCP client'})
 await expect(panel.getByLabel('Remote MCP URL')).toBeVisible()
 expect(await panel.evaluate(el=>el.scrollWidth<=el.clientWidth)).toBe(true)
 expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true)
})
