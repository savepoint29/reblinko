import './cdn-proxy'
import { test, expect } from '@playwright/test'

test.beforeEach(async ({ page }) => {
  await page.route(/\/(api\/trpc|v1)\//, route => route.abort('failed'))
})

const baseUrl = process.env.BLINKO_E2E_BASE_URL ?? 'http://127.0.0.1:1111'

async function fillEditor(page: any, mode: 'create' | 'edit', text: string) {
  const editor = page.getByTestId('blinko-editor-' + mode)
  await expect(editor).toBeVisible()
  const editable = editor.locator('[contenteditable="true"]:visible').first()
  // The CDN proxy has a 30s request budget; allow cold language assets to finish.
  await expect(editable).toBeVisible({ timeout: 45_000 })
  await editable.click()
  await editable.fill(text)
  // Collapse the selection left by contenteditable fill before toolbar insertion.
  await editable.press('ArrowRight')
}

function noteCard(page: any, text: string) {
  return page.locator('article.blinko-card').filter({ hasText: text }).first()
}

async function sendEditor(page: any, mode: 'create' | 'edit') {
  const editor = page.getByTestId('blinko-editor-' + mode)
  await editor.getByTestId('editor-send').click()
}

test('P5.9 upstream card sidebar and editor convergence workflow', async ({ page }) => {
  await page.route('**/api/trpc/notes.upsert**', route => route.abort('failed'))
  const stamp = Date.now()
  const referenceTarget = `P5.8 reference target ${stamp}`
  const migrationNote = `P5.8 editor migration note ${stamp}`
  const editedNote = `${migrationNote} edited`
  await page.goto(baseUrl + '/')
  await page.getByTestId('auth-name').fill(process.env.BLINKO_E2E_USER ?? 'docker-alpha-admin')
  await page.getByTestId('auth-password').fill(process.env.BLINKO_E2E_PASSWORD ?? 'docker-alpha-password')
  await page.getByTestId('auth-submit').click()
  await expect(page.getByTestId('nav-blinko')).toBeVisible()

  // Seed a real upstream-style tag and a note that can later be selected as a reference.
  await fillEditor(page, 'create', referenceTarget + ' #seedtag')
  await expect(page.getByTestId('editor-note-type')).toContainText('Blinko')
  await sendEditor(page, 'create')
  await expect(noteCard(page, referenceTarget)).toBeVisible()

  // Compose a second note using the migrated toolbar instead of page-level type routing.
  await fillEditor(page, 'create', migrationNote)
  await page.getByTestId('editor-note-type-button').click()
  await expect(page.getByTestId('editor-note-type')).toContainText('Note')

  // Pick an existing tag from the upstream HashtagButton-style popover.
  await page.getByTestId('editor-tags-button').click()
  const tagPopover = page.getByTestId('editor-tags-popover')
  await expect(tagPopover).toBeVisible()
  await tagPopover.getByRole('button', { name: '#seedtag' }).click()

  // Select an existing note reference.
  await page.getByTestId('editor-reference-button').click()
  const referencePopover = page.getByTestId('editor-reference-popover')
  await expect(referencePopover).toBeVisible()
  await referencePopover.getByPlaceholder('Search notes').fill(referenceTarget)
  const referenceChoice = referencePopover.getByRole('button').filter({ hasText: referenceTarget }).first()
  await expect(referenceChoice).toBeVisible()
  await referenceChoice.click()
  await expect(page.getByTestId('editor-references')).toContainText('Note #')

  // Upload before sending; the Rust adapter keeps the unattached resource and links it on upsert.
  await page.getByTestId('editor-file-input').setInputFiles({
    name: 'p58-editor.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('P5.8 upstream editor attachment'),
  })
  await expect(page.getByTestId('editor-attachments')).toContainText('p58-editor.txt')

  await sendEditor(page, 'create')

  // Note type selection inside Editor routes the saved item into Notes.
  await expect(page.getByTestId('nav-notes')).toHaveClass(/active/)
  const savedCard = noteCard(page, migrationNote)
  await expect(savedCard).toBeVisible()
  await expect(savedCard).toContainText('#seedtag')

  // Reopen the same note: attachment/reference state must be present in the migrated editor.
  await savedCard.locator('.card-time-button').dblclick()
  const editEditor = page.getByTestId('blinko-editor-edit')
  await expect(editEditor).toBeVisible()
  await expect(editEditor.getByTestId('editor-note-type')).toContainText('Note')
  await expect(editEditor.getByTestId('editor-attachments')).toContainText('p58-editor.txt')
  await expect(editEditor.getByTestId('editor-references')).toContainText('Note #')

  // Split view must not leak Vditor's preview action/device labels.
  const viewModeButton = editEditor.getByTitle('View mode')
  await viewModeButton.click()
  await page.getByRole('button', { name: 'Split view' }).click()
  await expect(editEditor).toHaveAttribute('data-view-mode', 'sv')
  await expect(editEditor.locator('.vditor-preview')).toBeVisible()
  await expect(editEditor.locator('.vditor-preview__action')).toBeHidden()

  // Raw mode hides the preview; rich text restores a visible WYSIWYG surface.
  await editEditor.getByTitle('View mode').click()
  await page.getByRole('button', { name: 'Raw Markdown' }).click()
  await expect(editEditor).toHaveAttribute('data-view-mode', 'raw')
  await expect(editEditor.locator('.vditor-preview')).toBeHidden()

  await editEditor.getByTitle('View mode').click()
  await page.getByRole('button', { name: 'Rich text' }).click()
  await expect(editEditor).toHaveAttribute('data-view-mode', 'wysiwyg')
  await expect(editEditor.locator('.vditor-wysiwyg [contenteditable="true"]:visible').first()).toBeVisible()

  // Fullscreen editor must cover the viewport instead of being clipped by the modal.
  await editEditor.getByTitle('Fullscreen').click()
  const fullscreenEditor = page.getByTestId('blinko-editor-edit')
  await expect(fullscreenEditor).toHaveAttribute('data-fullscreen', 'true')
  const box = await fullscreenEditor.boundingBox()
  expect(box).not.toBeNull()
  expect(box!.x).toBeLessThanOrEqual(5)
  expect(box!.y).toBeLessThanOrEqual(5)
  expect(box!.width).toBeGreaterThanOrEqual((await page.viewportSize())!.width - 10)
  expect(box!.height).toBeGreaterThanOrEqual((await page.viewportSize())!.height - 10)
  const headerBox = await page.locator('.upstream-header').boundingBox()
  expect(headerBox).not.toBeNull()
  const coveredByFullscreenEditor = await page.evaluate(({ x, y }) => {
    const top = document.elementFromPoint(x, y)
    return Boolean(top?.closest('[data-testid="blinko-editor-edit"][data-fullscreen="true"]'))
  }, {
    x: Math.round(headerBox!.x + Math.min(headerBox!.width / 2, 200)),
    y: Math.round(headerBox!.y + headerBox!.height / 2),
  })
  expect(coveredByFullscreenEditor).toBe(true)

  // Attachment/reference strips remain inside the fullscreen layout.
  await expect(fullscreenEditor.getByTestId('editor-attachments')).toBeVisible()
  await expect(fullscreenEditor.getByTestId('editor-references')).toBeVisible()
  await fullscreenEditor.getByTitle('Exit fullscreen').click()
  await expect(page.getByTestId('blinko-editor-edit')).toHaveAttribute('data-fullscreen', 'false')

  // Switch Note -> Todo inside the editor, edit content, and save via the same upstream send action.
  await editEditor.getByTestId('editor-note-type-button').click()
  await expect(editEditor.getByTestId('editor-note-type')).toContainText('Todo')
  await fillEditor(page, 'edit', editedNote + ' #seedtag')
  await sendEditor(page, 'edit')

  await expect(page.getByTestId('nav-todo')).toHaveClass(/active/)
  const todoCard = noteCard(page, editedNote)
  await expect(todoCard).toBeVisible()

  // P5.9 card: rich attachment/reference content comes from the list adapter.
  await expect(todoCard.getByText('p58-editor.txt')).toBeVisible()
  await expect(todoCard.getByText(/P5\.8 reference target/)).toBeVisible()

  // More-menu/context actions: pin and recover/archive are wired to Rust-supported actions.
  await todoCard.getByTitle('More').click()
  let menu = page.locator('[data-testid^="card-menu-"]:visible').first()
  await expect(menu).toBeVisible()
  await menu.getByRole('menuitem', { name: 'Pin' }).click()
  await expect(noteCard(page, editedNote).locator('.blinko-card-pin')).toBeVisible()

  const currentTodo = noteCard(page, editedNote)
  await currentTodo.getByTitle('Complete').click()
  await expect(currentTodo).toBeHidden()

  await page.getByTestId('nav-archived').click()
  const archivedTodo = noteCard(page, editedNote)
  await expect(archivedTodo).toBeVisible()
  await expect(archivedTodo.getByTitle('Restore')).toBeVisible()
  await archivedTodo.getByTitle('Restore').click()
  await expect(archivedTodo).toBeHidden()

  // Create a nested tag path so TagListPanel must render a parent/child tree.
  await page.getByTestId('nav-blinko').click()
  await fillEditor(page, 'create', 'P5.9 nested tag marker #p59/child')
  await sendEditor(page, 'create')
  await expect(noteCard(page, 'P5.9 nested tag marker')).toBeVisible()

  const parentTag = page.locator('.tag-tree-row').filter({ hasText: 'p59' }).first()
  await expect(parentTag).toBeVisible()
  const childTag = page.locator('.tag-tree-row').filter({ hasText: 'child' }).last()
  await expect(childTag).toBeVisible()
  await childTag.locator('.tag-tree-main').click()
  await expect(noteCard(page, 'P5.9 nested tag marker')).toBeVisible()
  await expect(noteCard(page, referenceTarget)).toBeHidden()

  // Clear tag filter and verify the current view is restored.
  await page.getByTitle('Clear tag filter').click()
  await expect(noteCard(page, referenceTarget)).toBeVisible()

  // Refreshing notes must preserve a deliberately collapsed tag branch.
  await parentTag.locator('.tag-tree-caret').click()
  await expect(childTag).toBeHidden()
  await page.getByTitle('Refresh', { exact: true }).click()
  await expect(noteCard(page, referenceTarget)).toBeVisible()
  await expect(childTag).toBeHidden()
  await parentTag.locator('.tag-tree-caret').click()
  await expect(childTag).toBeVisible()

  // Rust-backed with-file filter finds the migrated note carrying the uploaded attachment.
  await page.getByTestId('nav-todo').click()
  await page.getByTestId('search').fill(editedNote)
  await page.getByTestId('search').press('Enter')
  await page.getByTestId('search-filters').click()
  await page.getByTestId('filter-withFile').check()
  await expect(noteCard(page, editedNote)).toBeVisible()
  await page.getByRole('button', { name: 'Clear' }).click()

  // with-link follows the frozen Rust/upstream URL-link semantics.
  await page.getByTestId('nav-blinko').click()
  await fillEditor(page, 'create', 'P5.9 link marker https://example.com/p59')
  await sendEditor(page, 'create')
  await expect(noteCard(page, 'P5.9 link marker')).toBeVisible()
  await page.getByTestId('search-filters').click()
  await page.getByTestId('filter-withLink').check()
  await expect(noteCard(page, 'P5.9 link marker')).toBeVisible()
  await page.getByRole('button', { name: 'Clear' }).click()

  // withoutTag is a real backend filter rather than hashtag-text simulation.
  await fillEditor(page, 'create', 'P5.9 untagged marker')
  await sendEditor(page, 'create')
  await expect(noteCard(page, 'P5.9 untagged marker')).toBeVisible()
  await page.getByTestId('search-filters').click()
  await page.getByTestId('filter-withoutTag').check()
  await expect(noteCard(page, 'P5.9 untagged marker')).toBeVisible()
  await expect(noteCard(page, 'P5.9 nested tag marker')).toBeHidden()

  // hasTodo maps to upstream markdown checkbox filtering.
  await page.getByRole('button', { name: 'Clear' }).click()
  await fillEditor(page, 'create', 'P5.9 checklist marker\n- [ ] migrate card')
  await sendEditor(page, 'create')
  await expect(noteCard(page, 'P5.9 checklist marker')).toBeVisible()
  await page.getByTestId('search-filters').click()
  await page.getByTestId('filter-hasTodo').check()
  await expect(noteCard(page, 'P5.9 checklist marker')).toBeVisible()
  await expect(noteCard(page, 'P5.9 untagged marker')).toBeHidden()

  // Reset list filters, then exercise upstream-style share/trash/delete menu actions on a disposable card.
  await page.getByRole('button', { name: 'Clear' }).click()
  await page.getByTestId('nav-blinko').click()
  const actionCard = noteCard(page, 'P5.9 untagged marker')
  await expect(actionCard).toBeVisible()
  await actionCard.click({ button: 'right' })
  menu = page.locator('[data-testid^="card-menu-"]:visible').first()
  await menu.getByRole('menuitem', { name: 'Share' }).click()
  const shareDialog = page.locator('.modal-panel').filter({ hasText: 'Share' }).first()
  await expect(shareDialog).toBeVisible()
  await shareDialog.getByRole('button', { name: 'Enable public share' }).click()
  await expect(shareDialog.locator('input[readonly]')).toHaveValue(/\/share\//)
  await shareDialog.locator('header button').click()

  // Comments update the rich card counter as well as the open dialog.
  await actionCard.getByTitle('Comments').click()
  const commentsDialog = page.locator('.modal-panel').filter({ hasText: 'Comments' }).first()
  await commentsDialog.getByPlaceholder('Add comment…').fill('P5.9 card comment')
  await commentsDialog.getByRole('button', { name: 'Add', exact: true }).click()
  await expect(commentsDialog.locator('.comment-row')).toContainText('P5.9 card comment')
  await commentsDialog.locator('header button').click()
  await expect(actionCard.locator('.card-footer-right').getByTitle('Comments')).toContainText('1')
  await page.getByTitle('Refresh', { exact: true }).click()
  await expect(actionCard.locator('.card-footer-right').getByTitle('Comments')).toContainText('1')

  await actionCard.click({ button: 'right' })
  menu = page.locator('[data-testid^="card-menu-"]:visible').first()
  await menu.getByRole('menuitem', { name: 'Trash' }).click()
  await expect(actionCard).toBeHidden()

  await page.getByRole('complementary').getByTitle('Trash', { exact: true }).click()
  const trashedActionCard = noteCard(page, 'P5.9 untagged marker')
  await expect(trashedActionCard).toBeVisible()
  await trashedActionCard.click({ button: 'right' })
  menu = page.locator('[data-testid^="card-menu-"]:visible').first()
  await menu.getByRole('menuitem', { name: 'Delete permanently' }).click()
  await expect(trashedActionCard).toBeHidden()

  // Context-menu Edit keeps using the migrated P5.8 Editor.
  await page.getByTestId('nav-todo').click()
  await page.getByTestId('search').fill(editedNote)
  await page.getByTestId('search').press('Enter')
  await expect(noteCard(page, editedNote)).toBeVisible()

  // Right-click exposes the adapted upstream context menu and edit keeps using P5.8 Editor.
  const filteredCard = noteCard(page, editedNote)
  await filteredCard.click({ button: 'right' })
  menu = page.locator('[data-testid^="card-menu-"]:visible').first()
  await expect(menu).toBeVisible()
  await menu.getByRole('menuitem', { name: 'Edit' }).click()
  await expect(page.getByTestId('blinko-editor-edit')).toBeVisible()
})

test('P5.9 tag actions preserve cancelled icons and refresh filtered notes', async ({ page }) => {
  await page.goto(baseUrl + '/')
  await page.getByTestId('auth-name').fill(process.env.BLINKO_E2E_USER ?? 'docker-alpha-admin')
  await page.getByTestId('auth-password').fill(process.env.BLINKO_E2E_PASSWORD ?? 'docker-alpha-password')
  await page.getByTestId('auth-submit').click()
  await expect(page.getByTestId('nav-blinko')).toBeVisible()

  const marker = 'p59-actions-' + Date.now()
  await fillEditor(page, 'create', marker + ' #' + marker)
  await sendEditor(page, 'create')
  const card = noteCard(page, marker)
  await expect(card).toBeVisible()
  const row = page.locator('.tag-tree-row').filter({ hasText: marker })
  await row.locator('.tag-tree-main').click()

  const openMenu = async () => {
    await row.getByTitle('Tag actions').click()
    return page.locator('[data-testid^="tag-menu-"]:visible')
  }
  let menu = await openMenu()
  page.once('dialog', dialog => dialog.accept('🌿'))
  await menu.getByRole('menuitem', { name: 'Change icon' }).click()
  await expect(row.locator('.tag-emoji')).toHaveText('🌿')

  // Cancel must not issue an update that clears the previous icon.
  const iconUpdates: string[] = []
  page.on('request', request => {
    if (request.url().match(/\/api\/v2\/tags\/\d+\/icon$/)) iconUpdates.push(request.url())
  })
  menu = await openMenu()
  page.once('dialog', dialog => dialog.dismiss())
  await menu.getByRole('menuitem', { name: 'Change icon' }).click()
  await expect(row.locator('.tag-emoji')).toHaveText('🌿')

  // Failed mutations are shown to the user rather than becoming unhandled rejections.
  await page.route('**/api/v2/tags/*/icon', route => route.fulfill({
    status: 503,
    contentType: 'application/json',
    body: JSON.stringify({ error: 'Tag service unavailable' }),
  }))
  menu = await openMenu()
  page.once('dialog', dialog => dialog.accept('🍃'))
  await menu.getByRole('menuitem', { name: 'Change icon' }).click()
  await expect(page.getByRole('alert')).toContainText('Tag service unavailable')
  await page.unroute('**/api/v2/tags/*/icon')
  expect(iconUpdates).toHaveLength(1)

  menu = await openMenu()
  page.once('dialog', dialog => dialog.accept(marker + '-renamed'))
  await menu.getByRole('menuitem', { name: 'Rename', exact: true }).click()
  await expect(card).toContainText('#' + marker + '-renamed')

  // Deleting only the selected tag clears the invalid filter, keeps the note,
  // and refreshes its content instead of leaving the deleted hashtag on the card.
  menu = await openMenu()
  page.once('dialog', dialog => dialog.accept())
  await menu.getByRole('menuitem', { name: 'Delete tag only' }).click()
  await expect(row).toHaveCount(0)
  await expect(page.getByTitle('Clear tag filter')).toHaveCount(0)
  await expect(card).toBeVisible()
  await expect(card).not.toContainText('#' + marker)
})

test('P5.9 delayed filter responses cannot replace the current list', async ({ page }) => {
  await page.goto(baseUrl + '/')
  await page.getByTestId('auth-name').fill(process.env.BLINKO_E2E_USER ?? 'docker-alpha-admin')
  await page.getByTestId('auth-password').fill(process.env.BLINKO_E2E_PASSWORD ?? 'docker-alpha-password')
  await page.getByTestId('auth-submit').click()
  const marker = 'p59-race-' + Date.now()
  await fillEditor(page, 'create', marker)
  await sendEditor(page, 'create')
  await expect(noteCard(page, marker)).toBeVisible()

  let release!: () => void
  let received!: () => void
  let delivered!: () => void
  const held = new Promise<void>(resolve => { release = resolve })
  const captured = new Promise<void>(resolve => { received = resolve })
  const completed = new Promise<void>(resolve => { delivered = resolve })
  await page.route('**/api/v2/notes/cards?**', async route => {
    const input = new URL(route.request().url()).searchParams
    if (input.get('with_link') !== 'true') return route.continue()
    const response = await route.fetch()
    received()
    await held
    await route.fulfill({ response })
    delivered()
  })
  try {
    await page.getByTestId('search-filters').click()
    await page.getByTestId('filter-withLink').check()
    await captured
    await page.getByTestId('filter-withLink').uncheck()
    await expect(noteCard(page, marker)).toBeVisible()
    release()
    await completed
    await expect(noteCard(page, marker)).toBeVisible()
  } finally {
    release()
  }
})
