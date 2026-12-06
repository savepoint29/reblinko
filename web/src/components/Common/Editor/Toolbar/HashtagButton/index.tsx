import { useMemo, useState } from 'react'
import { IconButton } from '../IconButton'
import type { Tag } from '../../../../../api'

export function HashtagButton({
  tags,
  content,
  insertTag,
}: {
  tags: Tag[]
  content: string
  insertTag: (tag: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [search, setSearch] = useState('')
  const filtered = useMemo(() => {
    const needle = search.trim().replace(/^#/, '').toLowerCase()
    return tags.filter(tag => !needle || tag.name.toLowerCase().includes(needle)).slice(0, 60)
  }, [tags, search])

  const current = new Set(
    Array.from(content.matchAll(/(?:^|\s)#([^\s#]+)/g)).map(match => match[1]?.replace(/&nbsp;$/, '')),
  )

  return (
    <div className="editor-popover-root">
      <IconButton
        tooltip="Insert hashtag"
        icon="mingcute:hashtag-line"
        onClick={() => setOpen(value => !value)}
        active={open}
        testId="editor-tags-button"
      />
      {open && (
        <div className="editor-popover editor-tag-popover" data-testid="editor-tags-popover">
          <input
            autoFocus
            value={search}
            onChange={event => setSearch(event.target.value)}
            placeholder="Search tags"
          />
          <div className="editor-popover-list">
            {filtered.map(tag => (
              <button
                type="button"
                key={tag.id}
                className={current.has(tag.name) ? 'selected' : ''}
                onClick={() => {
                  insertTag(tag.name)
                  setOpen(false)
                  setSearch('')
                }}
              >
                <span>#{tag.name}</span>
                {current.has(tag.name) && <span>✓</span>}
              </button>
            ))}
            {filtered.length === 0 && search.trim() && (
              <button
                type="button"
                className="create-tag-option"
                onClick={() => {
                  insertTag(search.trim().replace(/^#/, ''))
                  setOpen(false)
                  setSearch('')
                }}
              >
                Insert #{search.trim().replace(/^#/, '')}
              </button>
            )}
            {filtered.length === 0 && !search.trim() && <div className="editor-popover-empty">No tags yet</div>}
          </div>
        </div>
      )}
    </div>
  )
}
