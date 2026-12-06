import { useEffect, useRef, useState } from 'react'
import type { AttachmentResponse, NoteResponse } from '../../generated'
import {
  noteDetail,
  listAttachments,
  upsertEditorNote,
  type Tag,
} from '../../api'
import Editor from '../Common/Editor'
import type { EditorFile, NoteType, OnSendContentType } from '../Common/Editor/type'

type Props = {
  mode: 'create' | 'edit'
  note?: NoteResponse | null
  defaultNoteType?: NoteType
  tags: Tag[]
  onSaved: (note: NoteResponse) => void | Promise<void>
}

function attachmentToEditorFile(file: AttachmentResponse): EditorFile {
  return {
    id: file.id,
    name: file.name,
    path: file.path,
    size: file.size,
    type: file.attachment_type,
    source: 'existing',
  }
}

// Adapted from Blinko 1.8.8 BlinkoEditor. Editor/UI responsibilities remain upstream-shaped;
// persistence is redirected through the Rust frontend adapter instead of BlinkoStore/tRPC.
export function BlinkoEditor({
  mode,
  note,
  defaultNoteType = 0,
  tags,
  onSaved,
}: Props) {
  const [content, setContent] = useState(note?.content ?? '')
  const [noteType, setNoteType] = useState<NoteType>((note?.note_type ?? defaultNoteType) as NoteType)
  const [originFiles, setOriginFiles] = useState<EditorFile[]>([])
  const [originReferences, setOriginReferences] = useState<number[]>([])
  const [loading, setLoading] = useState(false)
  const [loadedNoteId, setLoadedNoteId] = useState<number>()
  const [loadError, setLoadError] = useState('')
  const [reload, setReload] = useState(0)
  const saving = useRef(false)

  useEffect(() => {
    setContent(note?.content ?? '')
    setNoteType((note?.note_type ?? defaultNoteType) as NoteType)

    if (mode !== 'edit' || !note) {
      setOriginFiles([])
      setOriginReferences([])
      return
    }

    setLoadError('')
    setLoadedNoteId(undefined)
    let alive = true
    Promise.all([listAttachments(note.id), noteDetail(note.id)])
      .then(([files, detail]) => {
        if (!alive) return
        setOriginFiles(files.map(attachmentToEditorFile))
        if (!detail) throw new Error('Note unavailable')
        setOriginReferences((detail.references ?? []).map(item => item.note_id))
        setLoadedNoteId(note.id)
      })
      .catch(() => {
        if (!alive) return
        setLoadError('Could not load existing attachments and references. Retry before saving.')
      })

    return () => { alive = false }
  }, [mode, note?.id, defaultNoteType, reload])

  async function send(args: OnSendContentType) {
    if (saving.current || (mode === 'edit' && loadedNoteId !== note?.id)) {
      throw new Error('Wait for existing attachments and references before saving.')
    }
    saving.current = true
    setLoading(true)
    try {
      const saved = await upsertEditorNote({
        id: mode === 'edit' ? note?.id : undefined,
        content: args.content,
        noteType: args.noteType,
        references: args.references,
        attachments: args.files.map(file => ({
          id: file.id,
          name: file.name,
          path: file.path,
          size: file.size,
          type: file.type,
        })),
        metadata: args.metadata ?? null,
      })
      setContent(mode === 'create' ? '' : saved.content)
      await onSaved(saved)
    } finally {
      saving.current = false
      setLoading(false)
    }
  }

  if (mode === 'edit' && loadedNoteId !== note?.id) {
    return <section data-testid="editor-relations-loading" aria-busy={!loadError}>
      {loadError ? <><p role="alert">{loadError}</p><button onClick={() => setReload(value => value + 1)}>Retry loading note</button></>
        : <p role="status">Loading existing attachments and references…</p>}
    </section>
  }

  return (
    <Editor
      mode={mode}
      content={content}
      onChange={setContent}
      onSend={send}
      noteType={noteType}
      onNoteTypeChange={setNoteType}
      tags={tags}
      originFiles={originFiles}
      originReferences={originReferences}
      currentNoteId={note?.id}
      isSendLoading={loading}
      minHeight={mode === 'edit' ? 330 : 130}
    />
  )
}
