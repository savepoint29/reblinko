import { useEffect, useMemo, useRef, useState } from 'react'
import { Icon } from '@iconify/react'
import {
  deleteOnlyTag,
  deleteTagWithNotes,
  fullTagName,
  renameTag,
  setTagIcon,
  type Tag,
} from '../../api'
import { ContextMenu, type MenuItem } from './ContextMenu'

type TagNode = Tag & { children: TagNode[] }

function makeTree(tags: Tag[]): TagNode[] {
  const nodes = new Map<number, TagNode>()
  for (const tag of tags) nodes.set(tag.id, { ...tag, children: [] })

  const roots: TagNode[] = []
  for (const node of nodes.values()) {
    const parent = node.parent ? nodes.get(node.parent) : undefined
    if (parent && parent.id !== node.id) parent.children.push(node)
    else roots.push(node)
  }

  const sort = (items: TagNode[]) => {
    items.sort((a, b) => a.sortOrder - b.sortOrder || a.name.localeCompare(b.name))
    items.forEach(item => sort(item.children))
  }
  sort(roots)
  return roots
}

function TagVisual({ icon }: { icon: string }) {
  if (!icon) return <Icon icon="mingcute:hashtag-line" />
  return icon.includes(':') ? <Icon icon={icon} /> : <span className="tag-emoji">{icon}</span>
}

function TagRow({
  node,
  level,
  selectedTagId,
  expanded,
  onToggle,
  onSelect,
  onRefresh,
}: {
  node: TagNode
  level: number
  selectedTagId: number | null
  expanded: Set<number>
  onToggle: (id: number) => void
  onSelect: (tag: Tag) => void
  onRefresh: () => Promise<void>
}) {
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null)
  const [error, setError] = useState('')
  const branch = node.children.length > 0
  const isExpanded = expanded.has(node.id)
  const selected = selectedTagId === node.id

  async function doRename() {
    const currentPath = (await fullTagName(node.id)).replace(/^#/, '')
    const next = window.prompt('Rename tag path', currentPath)?.trim().replace(/^#/, '')
    if (!next || next === currentPath) return
    await renameTag(node.id, currentPath, next)
    await onRefresh()
  }

  async function doIcon() {
    const next = window.prompt('Tag icon (emoji or Iconify name)', node.icon || '')
    if (next == null) return
    await setTagIcon(node.id, next.trim())
    await onRefresh()
  }

  async function doDeleteOnly() {
    if (!window.confirm('Delete this tag only? Notes will be kept.')) return
    await deleteOnlyTag(node.id)
    await onRefresh()
  }

  async function doDeleteWithNotes() {
    if (!window.confirm('Delete this tag and all notes carrying it?')) return
    await deleteTagWithNotes(node.id)
    await onRefresh()
  }

  async function runAction(action: () => Promise<void>) {
    setError('')
    try {
      await action()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Tag update failed')
    }
  }

  const menuItems: MenuItem[] = [
    { key: 'rename', label: <><Icon icon="ic:outline-drive-file-rename-outline" /> Rename</>, onSelect: () => void runAction(doRename) },
    { key: 'icon', label: <><Icon icon="gg:smile" /> Change icon</>, onSelect: () => void runAction(doIcon) },
    { key: 'delete-tag', label: <><Icon icon="hugeicons:delete-02" /> Delete tag only</>, danger: true, onSelect: () => void runAction(doDeleteOnly) },
    { key: 'delete-with-notes', label: <><Icon icon="hugeicons:delete-02" /> Delete tag with notes</>, danger: true, onSelect: () => void runAction(doDeleteWithNotes) },
  ]

  return (
    <>
      <div className={'tag-tree-row' + (selected ? ' selected' : '')} style={{ paddingLeft: 6 + level * 16 }}>
        <button
          type="button"
          className="tag-tree-main"
          data-testid={'tag-' + node.id}
          onClick={() => onSelect(node)}
        >
          <span
            className={'tag-tree-caret' + (branch ? ' branch' : '')}
            onClick={event => {
              if (!branch) return
              event.stopPropagation()
              onToggle(node.id)
            }}
          >
            {branch
              ? <Icon icon={isExpanded ? 'gravity-ui:caret-down' : 'gravity-ui:caret-right'} />
              : (<TagVisual icon={node.icon} />)}
          </span>
          {branch && (
            <span className="tag-tree-branch-icon">
              {<TagVisual icon={node.icon} />}
            </span>
          )}
          <span className="tag-tree-name">{node.name}</span>
          {branch && <small>({node.children.length})</small>}
        </button>
        <button
          type="button"
          className="tag-tree-more"
          title="Tag actions"
          onClick={event => {
            event.stopPropagation()
            const rect = event.currentTarget.getBoundingClientRect()
            setMenu({ x: rect.right - 210, y: rect.bottom + 4 })
          }}
        >
          <Icon icon="ri:more-fill" />
        </button>
      </div>

      {error && <p role="alert" className="tag-action-error">{error}</p>}

      {branch && isExpanded && (
        <div>
          {node.children.map(child => (
            <TagRow
              key={child.id}
              node={child}
              level={level + 1}
              selectedTagId={selectedTagId}
              expanded={expanded}
              onToggle={onToggle}
              onSelect={onSelect}
              onRefresh={onRefresh}
            />
          ))}
        </div>
      )}

      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          items={menuItems}
          onClose={() => setMenu(null)}
          testId={'tag-menu-' + node.id}
        />
      )}
    </>
  )
}

export function TagListPanel({
  tags,
  selectedTagId,
  onSelect,
  onClear,
  onRefresh,
}: {
  tags: Tag[]
  selectedTagId: number | null
  onSelect: (tag: Tag) => void
  onClear: () => void
  onRefresh: () => Promise<void>
}) {
  const tree = useMemo(() => makeTree(tags), [tags])
  const [expanded, setExpanded] = useState<Set<number>>(() => new Set(tree.map(tag => tag.id)))
  const knownTags = useRef(new Set(tags.map(tag => tag.id)))

  useEffect(() => {
    const ids = new Set(tags.map(tag => tag.id))
    const newRoots = tree.filter(tag => !knownTags.current.has(tag.id))
    knownTags.current = ids
    setExpanded(current => {
      const next = new Set([...current].filter(id => ids.has(id)))
      newRoots.forEach(tag => next.add(tag.id))
      return next
    })
  }, [tags, tree])

  function toggle(id: number) {
    setExpanded(current => {
      const next = new Set(current)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  if (tags.length === 0) return null

  return (
    <section className="upstream-tag-panel">
      <div className="tag-panel-title">
        <span>Total tags</span>
        {selectedTagId != null && (
          <button type="button" onClick={onClear} title="Clear tag filter"><Icon icon="ph:x-bold" /></button>
        )}
      </div>
      <div className="tag-tree">
        {tree.map(node => (
          <TagRow
            key={node.id}
            node={node}
            level={0}
            selectedTagId={selectedTagId}
            expanded={expanded}
            onToggle={toggle}
            onSelect={onSelect}
            onRefresh={onRefresh}
          />
        ))}
      </div>
    </section>
  )
}
