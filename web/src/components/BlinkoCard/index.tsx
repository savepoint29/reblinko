import { useState } from 'react'
import { Icon } from '@iconify/react'
import type { CardNote } from '../../api'
import { ContextMenu, type MenuItem } from '../Common/ContextMenu'
import { CardFooter } from './cardFooter'
import { CardHeader } from './cardHeader'
import { NoteContent } from './noteContent'

type Props = {
  note: CardNote
  onEdit: () => void
  onTrash: () => void
  onDelete: () => void
  onToggleTop: () => void
  onToggleArchive: () => void
  onConvert: () => void
  onShare: () => void
  onComments: () => void
}

export function BlinkoCard({
  note,
  onEdit,
  onTrash,
  onDelete,
  onToggleTop,
  onToggleArchive,
  onConvert,
  onShare,
  onComments,
}: Props) {
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null)

  const items: MenuItem[] = [
    { key: 'edit', label: <><Icon icon="tabler:edit" /> Edit</>, onSelect: onEdit },
    ...(note.note_type === 2 ? [] : [{
      key: 'convert',
      label: <><Icon icon="ri:exchange-2-line" /> Convert to {note.note_type === 1 ? 'Blinko' : 'Note'}</>,
      onSelect: onConvert,
    }]),
    {
      key: 'pin',
      label: <><Icon icon="lets-icons:pin" /> {note.is_top ? 'Unpin' : 'Pin'}</>,
      onSelect: onToggleTop,
    },
    {
      key: 'archive',
      label: <><Icon icon="eva:archive-outline" /> {note.is_archived || note.is_recycle ? 'Recover' : 'Archive'}</>,
      onSelect: onToggleArchive,
    },
    ...(!note.is_recycle ? [{
      key: 'share',
      label: <><Icon icon="ic:outline-share" /> Share</>,
      onSelect: onShare,
    }] : []),
    {
      key: 'comment',
      label: <><Icon icon="akar-icons:comment" /> Comment</>,
      onSelect: onComments,
    },
    !note.is_recycle
      ? { key: 'trash', label: <><Icon icon="mingcute:delete-2-line" /> Trash</>, danger: true, onSelect: onTrash }
      : { key: 'delete', label: <><Icon icon="mingcute:delete-2-line" /> Delete permanently</>, danger: true, onSelect: onDelete },
  ]

  function openAt(x: number, y: number) {
    setMenu({ x, y })
  }

  return (
    <>
      <article
        className="blinko-card group-card"
        data-testid={'note-' + note.id}
        onDoubleClick={onEdit}
        onContextMenu={event => {
          event.preventDefault()
          openAt(event.clientX, event.clientY)
        }}
      >
        <CardHeader
          note={note}
          onCopy={() => navigator.clipboard?.writeText(note.content)}
          onComments={onComments}
          onShare={onShare}
          onTrash={onTrash}
          onTodoToggle={onToggleArchive}
          onOpenMenu={event => {
            const rect = event.currentTarget.getBoundingClientRect()
            openAt(rect.right - 210, rect.bottom + 4)
          }}
        />

        <button type="button" className="blinko-card-content-button" onClick={onEdit}>
          <NoteContent note={note} />
        </button>

        <CardFooter note={note} onConvert={onConvert} onComments={onComments} />
      </article>

      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          items={items}
          onClose={() => setMenu(null)}
          testId={'card-menu-' + note.id}
        />
      )}
    </>
  )
}
