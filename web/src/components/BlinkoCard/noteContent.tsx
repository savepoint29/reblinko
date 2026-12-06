import { Icon } from '@iconify/react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import type { CardNote } from '../../api'
import { ReferencesContent } from './referencesContent'

export function NoteContent({ note }: { note: CardNote }) {
  return (
    <>
      <div className="upstream-card-markdown markdown-body">
        <ReactMarkdown remarkPlugins={[remarkGfm]}>{note.content || ' '}</ReactMarkdown>
      </div>

      {note.attachments.length > 0 && (
        <div className="upstream-card-attachments">
          {note.attachments.map(file => (
            <span key={file.id} title={file.name}>
              <Icon icon="solar:paperclip-linear" />
              <span>{file.name}</span>
            </span>
          ))}
        </div>
      )}

      <ReferencesContent references={note.references} referencedBy={note.referencedBy} />
    </>
  )
}
