import { Icon } from '@iconify/react'
import type { MouseEvent } from 'react'
import type { CardNote } from '../../api'

export function CardHeader({
  note,
  onCopy,
  onComments,
  onShare,
  onTrash,
  onTodoToggle,
  onOpenMenu,
}: {
  note: CardNote
  onCopy: () => void
  onComments: () => void
  onShare: () => void
  onTrash: () => void
  onTodoToggle: () => void
  onOpenMenu: (event: MouseEvent<HTMLButtonElement>) => void
}) {
  return (
    <header className="blinko-card-header">
      {note.note_type === 2 && (
        <button
          type="button"
          className={'todo-complete-button' + (note.is_archived ? ' completed' : '')}
          title={note.is_archived ? 'Restore' : 'Complete'}
          onClick={event => {
            event.stopPropagation()
            onTodoToggle()
          }}
        >
          <Icon icon={note.is_archived ? 'solar:refresh-circle-bold' : 'mdi:circle-outline'} />
        </button>
      )}

      {note.is_share && <Icon className="shared-marker" icon="prime:eye" />}

      <button
        type="button"
        className="card-time-button"
        title="Updated time"
        onClick={event => event.stopPropagation()}
      >
        {new Date(note.updated_at_millis).toLocaleString()}
      </button>

      <div className="blinko-card-hover-actions">
        <button type="button" title="Copy" onClick={event => { event.stopPropagation(); onCopy() }}>
          <Icon icon="solar:copy-linear" />
        </button>
        <button type="button" title="Comments" onClick={event => { event.stopPropagation(); onComments() }}>
          <Icon icon="akar-icons:comment" />
        </button>
        <button type="button" title="Share" onClick={event => { event.stopPropagation(); onShare() }}>
          <Icon icon="tabler:share-2" />
        </button>
        <button type="button" title="Trash" className="danger-icon" onClick={event => { event.stopPropagation(); onTrash() }}>
          <Icon icon="mingcute:delete-2-line" />
        </button>
      </div>

      {note.is_top && <svg className="blinko-card-pin" role="img" aria-label="Pinned" viewBox="0 0 24 24" fill="currentColor"><path d="M6 3h12v18l-6-4-6 4V3Z" /></svg>}

      <button type="button" className="card-more-button" title="More" onClick={event => { event.stopPropagation(); onOpenMenu(event) }}>
        <Icon icon="fluent:more-vertical-16-regular" />
      </button>
    </header>
  )
}
