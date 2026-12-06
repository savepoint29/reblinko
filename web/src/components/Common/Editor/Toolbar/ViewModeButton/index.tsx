import { useState } from 'react'
import { IconButton } from '../IconButton'
import type { ViewMode } from '../../type'

const MODES: Array<{ key: ViewMode; label: string; icon: string }> = [
  { key: 'ir', label: 'Live preview', icon: 'tabler:eye' },
  { key: 'sv', label: 'Split view', icon: 'tabler:layout-columns' },
  { key: 'raw', label: 'Raw Markdown', icon: 'tabler:code' },
  { key: 'wysiwyg', label: 'Rich text', icon: 'tabler:eye-edit' },
]

export function ViewModeButton({
  viewMode,
  onChange,
}: {
  viewMode: ViewMode
  onChange: (mode: ViewMode) => void
}) {
  const [open, setOpen] = useState(false)
  const current = MODES.find(mode => mode.key === viewMode) ?? MODES[0]!
  return (
    <div className="editor-popover-root">
      <IconButton tooltip="View mode" icon={current.icon} onClick={() => setOpen(value => !value)} active={open} />
      {open && (
        <div className="editor-popover editor-mode-popover">
          <div className="editor-popover-list">
            {MODES.map(mode => (
              <button
                type="button"
                key={mode.key}
                className={mode.key === viewMode ? 'selected' : ''}
                onClick={() => {
                  onChange(mode.key)
                  setOpen(false)
                }}
              >
                <span>{mode.label}</span>
                {mode.key === viewMode && <span>✓</span>}
              </button>
            ))}
          </div>
        </div>
      )}
    </div>
  )
}
