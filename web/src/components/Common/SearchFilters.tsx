import { useEffect, useRef, useState } from 'react'
import { Icon } from '@iconify/react'

export type ActiveFilters = {
  withoutTag: boolean
  withFile: boolean
  withLink: boolean
  hasTodo: boolean
}

const ITEMS: Array<{ key: keyof ActiveFilters; label: string; icon: string }> = [
  { key: 'withoutTag', label: 'Without tag', icon: 'mingcute:hashtag-line' },
  { key: 'withFile', label: 'With file', icon: 'solar:paperclip-linear' },
  { key: 'withLink', label: 'With link', icon: 'fluent:document-link-24-regular' },
  { key: 'hasTodo', label: 'Has todo item', icon: 'solar:bill-check-linear' },
]

export function SearchFilters({
  filters,
  onChange,
}: {
  filters: ActiveFilters
  onChange: (filters: ActiveFilters) => void
}) {
  const [open, setOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const count = Object.values(filters).filter(Boolean).length

  useEffect(() => {
    const close = (event: MouseEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false)
    }
    window.addEventListener('mousedown', close)
    return () => window.removeEventListener('mousedown', close)
  }, [])

  return (
    <div className="search-filter-root" ref={root}>
      <button
        type="button"
        className={'ghost-icon search-filter-trigger' + (count ? ' active' : '')}
        title="Filters"
        data-testid="search-filters"
        onClick={() => setOpen(value => !value)}
      >
        <Icon icon="solar:filter-linear" />
        {count > 0 && <span>{count}</span>}
      </button>
      {open && (
        <div className="search-filter-popover" data-testid="search-filter-popover">
          <header>
            <strong>Filters</strong>
            {count > 0 && (
              <button
                type="button"
                onClick={() => onChange({ withoutTag: false, withFile: false, withLink: false, hasTodo: false })}
              >
                Clear
              </button>
            )}
          </header>
          {ITEMS.map(item => (
            <label key={item.key}>
              <span><Icon icon={item.icon} /> {item.label}</span>
              <input
                type="checkbox"
                checked={filters[item.key]}
                onChange={event => onChange({ ...filters, [item.key]: event.target.checked })}
                data-testid={'filter-' + item.key}
              />
            </label>
          ))}
        </div>
      )}
    </div>
  )
}
