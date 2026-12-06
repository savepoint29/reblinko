import { Icon } from '@iconify/react'
import type { CardReference } from '../../api'

export function ReferencesContent({
  references,
  referencedBy,
}: {
  references: CardReference[]
  referencedBy: CardReference[]
}) {
  if (references.length === 0 && referencedBy.length === 0) return null

  return (
    <div className="card-reference-block">
      {references.length > 0 && (
        <div className="card-reference-group">
          <span className="card-reference-title"><Icon icon="fluent:document-link-24-regular" /> References</span>
          <div className="card-reference-list">
            {references.map(item => (
              <span key={'to-' + item.noteId} title={item.content}>
                <b>#{item.noteId}</b> {item.content.trim().slice(0, 60) || 'Untitled note'}
              </span>
            ))}
          </div>
        </div>
      )}
      {referencedBy.length > 0 && (
        <div className="card-reference-group">
          <span className="card-reference-title"><Icon icon="solar:link-round-angle-linear" /> Referenced by</span>
          <div className="card-reference-list">
            {referencedBy.map(item => (
              <span key={'from-' + item.noteId} title={item.content}>
                <b>#{item.noteId}</b> {item.content.trim().slice(0, 60) || 'Untitled note'}
              </span>
            ))}
          </div>
        </div>
      )}
    </div>
  )
}
