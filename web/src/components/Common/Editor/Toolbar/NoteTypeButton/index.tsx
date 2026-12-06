import { IconButton } from '../IconButton'
import type { NoteType } from '../../type'

const TYPES: Record<NoteType, { label: string; icon: string; className: string }> = {
  0: { label: 'Blinko', icon: 'basil:lightning-solid', className: 'blinko' },
  1: { label: 'Note', icon: 'solar:notes-minimalistic-bold-duotone', className: 'note' },
  2: { label: 'Todo', icon: 'solar:folder-check-bold', className: 'todo' },
}

// Adapted from Blinko 1.8.8 NoteTypeButton: tap cycles BLINKO -> NOTE -> TODO -> BLINKO.
export function NoteTypeButton({
  noteType,
  setNoteType,
}: {
  noteType: NoteType
  setNoteType: (noteType: NoteType) => void
}) {
  const meta = TYPES[noteType]
  const next = ((noteType + 1) % 3) as NoteType
  return (
    <span className={'note-type-button type-' + meta.className} data-testid="editor-note-type">
      <IconButton
        tooltip={meta.label + ' · click to switch type'}
        icon={meta.icon}
        onClick={() => setNoteType(next)}
        testId="editor-note-type-button"
      />
      <span>{meta.label}</span>
    </span>
  )
}
