import { Icon } from '@iconify/react'
import type { CardNote } from '../../api'

function meta(note: CardNote) {
  if (note.note_type === 2) return { label: 'Todo', icon: 'solar:folder-check-bold', className: 'todo' }
  if (note.note_type === 1) return { label: 'Note', icon: 'solar:notes-minimalistic-bold-duotone', className: 'note' }
  return { label: 'Blinko', icon: 'basil:lightning-solid', className: 'blinko' }
}

export function CardFooter({
  note,
  onConvert,
  onComments,
}: {
  note: CardNote
  onConvert: () => void
  onComments: () => void
}) {
  const type = meta(note)
  return (
    <footer className="blinko-card-footer">
      <button
        type="button"
        className={'card-type-button ' + type.className}
        title={note.note_type === 2 ? 'Todo' : note.note_type === 1 ? 'Convert to Blinko' : 'Convert to Note'}
        onClick={event => {
          event.stopPropagation()
          if (note.note_type !== 2) onConvert()
        }}
      >
        <Icon icon={type.icon} />
        <strong>{type.label}</strong>
        {note.is_archived && <span>· Archived</span>}
      </button>

      <div className="card-footer-right">
        {note.commentCount > 0 && (
          <button type="button" title="Comments" onClick={event => { event.stopPropagation(); onComments() }}>
            <Icon icon="akar-icons:comment" />
            <span>{note.commentCount}</span>
          </button>
        )}
        {note.references.length > 0 && (
          <span title="References"><Icon icon="fluent:document-link-24-regular" />{note.references.length}</span>
        )}
        {note.attachments.length > 0 && (
          <span title="Attachments"><Icon icon="solar:paperclip-linear" />{note.attachments.length}</span>
        )}
      </div>
    </footer>
  )
}
