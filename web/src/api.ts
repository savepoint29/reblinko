import { BlinkoClient, type AttachmentResponse, type NoteResponse } from './generated'

export type Tag = { id: number; name: string; icon: string; parent: number | null; sortOrder: number }
export type CommentItem = { id: number; content: string; replies?: CommentItem[] }

export type CardAttachment = {
  id: number
  name: string
  path: string
  size: string | number
  type: string
}

export type CardReference = {
  noteId: number
  content: string
}

export type CardNote = NoteResponse & {
  attachments: CardAttachment[]
  references: CardReference[]
  referencedBy: CardReference[]
  commentCount: number
  historyCount: number
}

export type NoteListFilters = {
  searchText?: string
  noteType?: number
  archived?: boolean
  recycle?: boolean
  tagId?: number | null
  withoutTag?: boolean
  withFile?: boolean
  withLink?: boolean
  hasTodo?: boolean
}
export type ResourceBrowserItem = {
  id: number
  path: string
  name: string
  size: string | number
  type: string
  noteId: number | null
  isFolder?: boolean
  folderName?: string | null
}

export type EditorAttachmentInput = {
  id?: number
  name: string
  path: string
  size: string | number
  type: string
}

export type PublicShareDetail = {
  hasPassword: boolean
  data: null | {
    id: number
    content: string
    attachments?: Array<{ id: number; name: string; path: string; type?: string }>
  }
  error: string | null
}

const TOKEN_KEY = 'blinko-rust-token'

export function getToken(): string | undefined {
  return localStorage.getItem(TOKEN_KEY) || undefined
}

export function saveToken(token?: string) {
  if (token) localStorage.setItem(TOKEN_KEY, token)
  else localStorage.removeItem(TOKEN_KEY)
}

export const client = new BlinkoClient('', getToken())

export function setClientToken(token?: string) {
  saveToken(token)
  client.setToken(token)
}

function noteFilters(filters: NoteListFilters = {}) {
  return {
    page: 1, size: 100,
    note_type: filters.noteType === -1 ? undefined : filters.noteType,
    is_archived: filters.archived ?? false,
    is_recycle: filters.recycle ?? false,
    search_text: filters.searchText ?? '',
    tag_id: filters.tagId ?? undefined,
    without_tag: filters.withoutTag ?? false,
    with_file: filters.withFile ?? false,
    with_link: filters.withLink ?? false,
    has_todo: filters.hasTodo ?? false,
  }
}

export async function searchNotes(searchText: string, options: { noteType?: number; archived?: boolean; recycle?: boolean } = {}): Promise<NoteResponse[]> {
  return (await client.listNotes(noteFilters({ ...options, searchText }))).items
}

export async function listCardNotes(filters: NoteListFilters = {}): Promise<CardNote[]> {
  const result = await client.listNoteCards(noteFilters(filters))
  return result.items.map(detail => ({
    ...detail.note,
    attachments: detail.attachments.map(a => ({ id: a.id, name: a.name, path: a.path, size: a.size, type: a.attachment_type })),
    references: detail.references.map(r => ({ noteId: r.note_id, content: r.content })),
    referencedBy: detail.referenced_by.map(r => ({ noteId: r.note_id, content: r.content })),
    commentCount: detail.comment_count,
    historyCount: detail.history_count,
  }))
}

export async function convertNoteType(noteId: number, noteType: number): Promise<NoteResponse> {
  return client.updateNote(noteId, { note_type: noteType })
}

function tagView(tag: import('./generated').TagResponse): Tag {
  return { ...tag, sortOrder: tag.sort_order }
}
export async function listTags(): Promise<Tag[]> { return (await client.listTags()).map(tagView) }
export async function setTagIcon(id: number, icon: string): Promise<Tag> { return tagView(await client.updateTagIcon(id, { icon })) }
export async function fullTagName(id: number): Promise<string> { return client.getTagFullName(id) }
export async function renameTag(id: number, oldName: string, newName: string): Promise<void> { await client.renameTag(id, { old_name: oldName, new_name: newName }) }
export async function deleteOnlyTag(id: number): Promise<void> { await client.deleteTag(id) }
export async function deleteTagWithNotes(id: number): Promise<void> { await client.deleteTagWithNotes(id) }
export async function updateTagOrder(id: number, sortOrder: number): Promise<Tag> { return tagView(await client.updateTagOrder(id, { sort_order: sortOrder })) }
export async function listComments(noteId: number): Promise<CommentItem[]> { return (await client.listComments(noteId, { page: 1, size: 50, ascending: true })).items }
export async function addComment(noteId: number, content: string): Promise<void> { await client.createComment(noteId, { content }) }
export async function noteDetail(noteId: number) { return client.getNoteDetail(noteId) }
export async function syncReferences(noteId: number, references: number[]): Promise<void> { await client.updateNote(noteId, { references }) }
export async function shareNote(noteId: number, password = ''): Promise<NoteResponse> { return client.shareNote(noteId, { password, is_cancel: false }) }
export async function cancelShare(noteId: number): Promise<void> { await client.shareNote(noteId, { is_cancel: true }) }

export async function listAttachments(noteId: number): Promise<AttachmentResponse[]> {
  return client.listNoteAttachments(noteId)
}

export async function publicShareDetail(shareEncryptedUrl: string, password?: string): Promise<PublicShareDetail> {
  const result = await client.getPublicShare({ share_key: shareEncryptedUrl, password: password || null })
  return {
    hasPassword: result.has_password,
    error: result.error,
    data: result.data ? { ...result.data, attachments: result.data.attachments.map(a => ({ ...a, type: a.attachment_type })) } : null,
  }
}

export async function restoreNote(noteId: number): Promise<NoteResponse> {
  return client.updateNote(noteId, { is_recycle: false })
}

export async function archiveNote(noteId: number, archived: boolean): Promise<NoteResponse> {
  return client.updateNote(noteId, { is_archived: archived })
}

export async function pinNote(noteId: number, pinned: boolean): Promise<NoteResponse> {
  return client.updateNote(noteId, { is_top: pinned })
}


export async function listEditorReferenceNotes(searchText = ''): Promise<NoteResponse[]> {
  if (!searchText.trim()) {
    return (await client.listNotes({
      page: 1,
      size: 100,
      is_archived: false,
      is_recycle: false,
      direction: 'desc',
      time_order: 'updated_at',
    })).items
  }
  return searchNotes(searchText.trim(), {})
}

export async function listResourceBrowser(searchText = ''): Promise<ResourceBrowserItem[]> {
  const items = await client.listResourceBrowser({ page: 1, size: 100, search_text: searchText })
  return items.map(item => ({
    id: item.id ?? 0, path: item.path, name: item.name,
    size: item.size ?? 0, type: item.attachment_type ?? 'folder',
    noteId: item.note_id, isFolder: item.is_folder, folderName: item.folder_name,
  }))
}

export async function uploadEditorFile(file: File): Promise<EditorAttachmentInput> {
  const uploaded = await client.uploadResource(
    { name: file.name, type: file.type || 'application/octet-stream' },
    file,
  )
  return {
    id: uploaded.id,
    name: uploaded.name,
    path: uploaded.path,
    size: uploaded.size,
    type: uploaded.attachment_type || file.type || 'application/octet-stream',
  }
}

export async function upsertEditorNote(input: {
  id?: number
  content: string
  noteType: number
  references: number[]
  attachments: EditorAttachmentInput[]
  metadata?: Record<string, unknown> | null
}): Promise<NoteResponse> {
  const body = {
    content: input.content,
    note_type: input.noteType,
    references: input.references,
    attachment_paths: input.attachments.map(file => file.path),
    metadata: input.metadata ?? null,
  }
  return input.id === undefined
    ? client.createNote(body)
    : client.updateNote(input.id, body)
}


export async function deleteEditorResource(id: number): Promise<void> {
  await client.deleteResource(id)
}
