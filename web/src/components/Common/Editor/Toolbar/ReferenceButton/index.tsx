import { useEffect, useMemo, useState } from 'react'
import { IconButton } from '../IconButton'
import { listEditorReferenceNotes } from '../../../../../api'
import type { NoteResponse } from '../../../../../generated'

export function ReferenceButton({
  references,
  onChange,
  currentNoteId,
}: {
  references: number[]
  onChange: (references: number[]) => void
  currentNoteId?: number
}) {
  const [open, setOpen] = useState(false)
  const [search, setSearch] = useState('')
  const [notes, setNotes] = useState<NoteResponse[]>([])
  const [loading, setLoading] = useState(false)

  useEffect(() => {
    if (!open) return
    let alive = true
    setLoading(true)
    listEditorReferenceNotes(search)
      .then(items => alive && setNotes(items))
      .finally(() => alive && setLoading(false))
    return () => { alive = false }
  }, [open, search])

  const filtered = useMemo(
    () => notes.filter(note => note.id !== currentNoteId && !references.includes(note.id)).slice(0, 40),
    [notes, references, currentNoteId],
  )

  return (
    <div className="editor-popover-root">
      <IconButton
        tooltip="Reference note"
        icon="fluent:document-link-24-regular"
        onClick={() => setOpen(value => !value)}
        active={open}
        testId="editor-reference-button"
      />
      {open && (
        <div className="editor-popover editor-reference-popover" data-testid="editor-reference-popover">
          <input
            autoFocus
            value={search}
            onChange={event => setSearch(event.target.value)}
            placeholder="Search notes"
          />
          <div className="editor-popover-list">
            {loading && <div className="editor-popover-empty">Loading…</div>}
            {!loading && filtered.map(note => (
              <button
                type="button"
                key={note.id}
                onClick={() => {
                  onChange([...references, note.id])
                  setOpen(false)
                  setSearch('')
                }}
              >
                <span className="reference-id">#{note.id}</span>
                <span>{note.content.trim().slice(0, 80) || 'Untitled note'}</span>
              </button>
            ))}
            {!loading && filtered.length === 0 && <div className="editor-popover-empty">No note found</div>}
          </div>
        </div>
      )}
    </div>
  )
}
