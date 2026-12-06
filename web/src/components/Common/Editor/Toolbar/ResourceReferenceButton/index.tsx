import { useEffect, useState } from 'react'
import { IconButton } from '../IconButton'
import { listResourceBrowser, type ResourceBrowserItem } from '../../../../../api'
import type { EditorFile } from '../../type'

export function ResourceReferenceButton({
  files,
  onAdd,
}: {
  files: EditorFile[]
  onAdd: (file: EditorFile) => void
}) {
  const [open, setOpen] = useState(false)
  const [search, setSearch] = useState('')
  const [items, setItems] = useState<ResourceBrowserItem[]>([])

  useEffect(() => {
    if (!open) return
    let alive = true
    listResourceBrowser(search)
      .then(value => alive && setItems(value.filter(item => !item.isFolder)))
      .catch(() => alive && setItems([]))
    return () => { alive = false }
  }, [open, search])

  return (
    <div className="editor-popover-root">
      <IconButton
        tooltip="Reference resource"
        icon="hugeicons:file-link"
        onClick={() => setOpen(value => !value)}
        active={open}
        testId="editor-resource-reference-button"
      />
      {open && (
        <div className="editor-popover editor-resource-popover" data-testid="editor-resource-popover">
          <input autoFocus value={search} onChange={event => setSearch(event.target.value)} placeholder="Search resources" />
          <div className="editor-resource-warning">
            Unattached resources can be linked here. Resources already owned by another note stay read-only until multi-note resource links are implemented.
          </div>
          <div className="editor-popover-list">
            {items.slice(0, 40).map(item => {
              const alreadySelected = files.some(file => file.path === item.path)
              const canSelect = item.noteId == null && !alreadySelected
              return (
                <button
                  type="button"
                  key={item.id ?? item.path}
                  disabled={!canSelect}
                  title={item.noteId != null ? 'Already attached to a note' : alreadySelected ? 'Already selected' : 'Reference resource'}
                  onClick={() => {
                    if (!canSelect) return
                    onAdd({
                      id: item.id,
                      name: item.name,
                      path: item.path,
                      size: item.size,
                      type: item.type || 'application/octet-stream',
                      source: 'resource',
                    })
                    setOpen(false)
                    setSearch('')
                  }}
                >
                  <span>{item.name}</span>
                  <small>{item.noteId != null ? 'in use' : alreadySelected ? 'selected' : item.type || 'file'}</small>
                </button>
              )
            })}
            {items.length === 0 && <div className="editor-popover-empty">No resources found</div>}
          </div>
        </div>
      )}
    </div>
  )
}
