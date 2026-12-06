import './cdn-proxy'
import { test, expect } from '@playwright/test'
const base=process.env.BLINKO_E2E_BASE_URL ?? 'http://127.0.0.1:33075'
const user=process.env.BLINKO_E2E_USER ?? 'p8-admin'
const password=process.env.BLINKO_E2E_PASSWORD ?? 'p8-fixture-password'
// The bundled editor must save successfully even when its former transport is unavailable.
test.beforeEach(async ({ page }) => {
 await page.route(/\/(api\/trpc|v1)\//, route => route.abort('failed'))
})
async function fixture(request:any) {
 const login=await request.post(base+'/api/v2/auth/login',{data:{name:user,password}})
 expect(login.ok()).toBeTruthy();const {token}=await login.json();const headers={authorization:'Bearer '+token}
 const target=await (await request.post(base+'/api/v2/notes',{headers,data:{content:'P85 reference '+Date.now(),note_type:0}})).json()
 const note=await (await request.post(base+'/api/v2/notes',{headers,data:{content:'P85 edited '+Date.now(),note_type:0}})).json()
 expect((await request.post(base+'/api/trpc/notes.upsert',{headers,data:{json:{id:note.id,type:-1,references:[target.id]}}})).ok()).toBeTruthy()
 return {note,target,headers}
}
async function open(page:any,note:any) {
 await page.goto(base);await page.getByTestId('auth-name').fill(user);await page.getByTestId('auth-password').fill(password);await page.getByTestId('auth-submit').click()
 await expect(page.getByTestId('note-'+note.id)).toBeVisible();await page.getByTestId('note-'+note.id).locator('.card-time-button').dblclick()
}
async function assertRefs(request:any,note:any,target:any,headers:any) {
 const response=await request.post(base+'/api/trpc/notes.detail',{headers,data:{json:{id:note.id}}})
 const data=await response.json();expect(data.result.data.json.references.map((r:any)=>r.toNoteId)).toContain(target.id)
}
test('delayed detail blocks a fast edit save and preserves references when released',async({page,request})=>{
 const f=await fixture(request);let release!:()=>void;const gate=new Promise<void>(resolve=>release=resolve)
 await page.route('**/api/v2/notes/*/detail**',async route=>{await gate;await route.continue()})
 try {
  await open(page,f.note)
  await expect(page.getByTestId('editor-relations-loading')).toBeVisible()
  await expect(page.getByTestId('blinko-editor-edit').getByTestId('editor-send')).toHaveCount(0)
  await assertRefs(request,f.note,f.target,f.headers)
 } finally {release()}
 const editor=page.getByTestId('blinko-editor-edit');await expect(editor.getByTestId('editor-references')).toContainText('Note #'+f.target.id)
 const saved=page.waitForResponse(r=>r.url().endsWith('/api/v2/notes/'+f.note.id)&&r.request().method()==='PATCH')
 await editor.getByTestId('editor-send').click();expect((await saved).ok()).toBeTruthy();await assertRefs(request,f.note,f.target,f.headers)
})
test('detail failure offers retry and never sends empty references',async({page,request})=>{
 const f=await fixture(request);let failed=false
 await page.route('**/api/v2/notes/*/detail**',async route=>{if(!failed){failed=true;await route.fulfill({status:503,body:'unavailable'})}else await route.continue()})
 await open(page,f.note);await expect(page.getByRole('alert')).toContainText('Retry before saving')
 await expect(page.getByTestId('blinko-editor-edit').getByTestId('editor-send')).toHaveCount(0);await assertRefs(request,f.note,f.target,f.headers)
 await page.getByRole('button',{name:'Retry loading note'}).click()
 const editor=page.getByTestId('blinko-editor-edit');await expect(editor.getByTestId('editor-references')).toContainText('Note #'+f.target.id)
 const saved=page.waitForResponse(r=>r.url().endsWith('/api/v2/notes/'+f.note.id)&&r.request().method()==='PATCH')
 await editor.getByTestId('editor-send').click();expect((await saved).ok()).toBeTruthy();await assertRefs(request,f.note,f.target,f.headers)
})
