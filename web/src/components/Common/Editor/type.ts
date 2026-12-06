import type { EditorAttachmentInput } from '../../../api'

export type NoteType = 0 | 1 | 2
export type ViewMode = 'ir' | 'sv' | 'raw' | 'wysiwyg'

export type EditorFile = EditorAttachmentInput & {
  id?: number
  source: 'existing' | 'upload' | 'resource'
}

export type OnSendContentType = {
  content: string
  files: EditorFile[]
  noteType: NoteType
  references: number[]
  metadata?: Record<string, unknown> | null
}
