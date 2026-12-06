import { FormEvent, useEffect, useMemo, useRef, useState } from 'react'
import { Icon } from '@iconify/react'
import Masonry from 'react-masonry-css'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import type { AuthUser, NoteResponse } from './generated'
import {
  addComment,
  archiveNote,
  cancelShare,
  client,
  convertNoteType,
  getToken,
  noteDetail,
  listCardNotes,
  listComments,
  listTags,
  pinNote,
  publicShareDetail,
  restoreNote,
  saveToken,
  setClientToken,
  shareNote,
  type CardNote,
  type CommentItem,
  type Tag,
} from './api'
import { McpSettings } from './components/McpSettings'
import { McpClientSettings } from './components/McpClientSettings'
import { DataOperations } from './components/DataOperations'
import { JobStatus } from './components/JobStatus'
import { AiWorkspace } from './components/AI'
import { BlinkoCard } from './components/BlinkoCard'
import { InlineSubmit, Modal } from './components/Dialogs'
import { BlinkoEditor } from './components/BlinkoEditor'
import { SearchFilters, type ActiveFilters } from './components/Common/SearchFilters'
import { TagListPanel } from './components/Common/TagListPanel'

type Screen = 'loading' | 'setup' | 'login' | 'app'
type ViewMode = 'blinko' | 'notes' | 'todo' | 'archived' | 'trash'

const NAV_ITEMS: Array<{ key: ViewMode; label: string; icon: string }> = [
  { key: 'blinko', label: 'Blinko', icon: 'basil:lightning-outline' },
  { key: 'notes', label: 'Notes', icon: 'hugeicons:note' },
  { key: 'todo', label: 'Todo', icon: 'solar:bill-check-linear' },
  { key: 'archived', label: 'Archived', icon: 'solar:box-broken' },
  { key: 'trash', label: 'Trash', icon: 'hugeicons:delete-02' },
]

const TYPE_FOR_VIEW: Partial<Record<ViewMode, number>> = {
  blinko: 0,
  notes: 1,
  todo: 2,
}

function ErrorBanner({ error, onClose }: { error: string; onClose: () => void }) {
  return (
    <div className="toast-error">
      <Icon icon="solar:danger-triangle-linear" />
      <span>{error}</span>
      <button onClick={onClose}><Icon icon="ph:x-bold" /></button>
    </div>
  )
}

function AuthScreen({
  setup,
  onAuthenticated,
}: {
  setup: boolean
  onAuthenticated: (user: AuthUser) => void
}) {
  const [name, setName] = useState('')
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  async function submit(event: FormEvent) {
    event.preventDefault()
    setBusy(true)
    setError('')
    try {
      const result = setup
        ? await client.initializeSetup({ name, password })
        : await client.login({ name, password })
      setClientToken(result.token)
      onAuthenticated(result.user)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Authentication failed')
    } finally {
      setBusy(false)
    }
  }

  return (
    <main className="signin-page">
      <div className="signin-halo halo-yellow" />
      <div className="signin-halo halo-purple" />
      <section className="signin-card">
        <div className="signin-brand">
          <div className="logo-box"><Icon icon="basil:lightning-solid" /></div>
          <div>
            <h1>Blinko</h1>
            <p>Rust Edition</p>
          </div>
        </div>
        <h2>{setup ? 'Set up your workspace' : 'Welcome back'}</h2>
        <p className="signin-copy">
          {setup ? 'Create the first administrator account to start using Blinko.' : 'Sign in to continue to your notes.'}
        </p>
        {error && <ErrorBanner error={error} onClose={() => setError('')} />}
        <form onSubmit={submit} className="signin-form">
          <label>
            <span>Username</span>
            <div className="input-with-icon">
              <Icon icon="solar:user-linear" />
              <input data-testid="auth-name" value={name} onChange={e => setName(e.target.value)} autoFocus />
            </div>
          </label>
          <label>
            <span>Password</span>
            <div className="input-with-icon">
              <Icon icon="solar:lock-password-linear" />
              <input
                data-testid="auth-password"
                type="password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                minLength={setup ? 8 : undefined}
              />
            </div>
          </label>
          <button data-testid="auth-submit" className="signin-submit" disabled={busy || !name || !password}>
            {busy ? 'Working…' : setup ? 'Create workspace' : 'Sign in'}
            {!busy && <Icon icon="solar:arrow-right-linear" />}
          </button>
        </form>
      </section>
    </main>
  )
}

function PublicShare({ shareId }: { shareId: string }) {
  const [password, setPassword] = useState('')
  const [detail, setDetail] = useState<any>(null)
  const [error, setError] = useState('')

  async function load() {
    setError('')
    try {
      const next = await publicShareDetail(shareId, password)
      setDetail(next)
      if (next.error) setError(next.error)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Unable to load shared note')
    }
  }

  useEffect(() => { void load() }, [shareId])

  return (
    <main className="public-share-page">
      <section className="public-share-wrap">
        <header className="public-share-brand">
          <div className="logo-box small"><Icon icon="basil:lightning-solid" /></div>
          <strong>Blinko</strong>
        </header>
        {error && <ErrorBanner error={error} onClose={() => setError('')} />}
        {detail?.hasPassword && !detail?.data ? (
          <div className="share-password-card">
            <Icon icon="solar:lock-password-linear" />
            <h2>Protected note</h2>
            <input type="password" value={password} onChange={e => setPassword(e.target.value)} placeholder="Share password" />
            <button className="primary-action" onClick={load}>Open</button>
          </div>
        ) : detail?.data ? (
          <article className="public-note-card">
            <div className="markdown-body expanded">
              <ReactMarkdown remarkPlugins={[remarkGfm]}>{detail.data.content}</ReactMarkdown>
            </div>
            {(detail.data.attachments ?? []).length > 0 && (
              <div className="public-files">
                {(detail.data.attachments ?? []).map((file: any) => (
                  <a key={file.id} href={file.path} target="_blank" rel="noreferrer">
                    <Icon icon="solar:paperclip-linear" /> {file.name}
                  </a>
                ))}
              </div>
            )}
          </article>
        ) : (
          <div className="empty-state">Shared note unavailable.</div>
        )}
      </section>
    </main>
  )
}

function App() {
  const shareMatch = location.pathname.match(/^\/share\/([^/]+)$/)
  if (shareMatch) return <PublicShare shareId={decodeURIComponent(shareMatch[1])} />

  const [screen, setScreen] = useState<Screen>('loading')
  const [user, setUser] = useState<AuthUser | null>(null)
  const [view, setView] = useState<ViewMode>('blinko')
  const [aiOpen, setAiOpen] = useState(false)
  const [notes, setNotes] = useState<CardNote[]>([])
  const [tags, setTags] = useState<Tag[]>([])
  const [search, setSearch] = useState('')
  const [selectedTagId, setSelectedTagId] = useState<number | null>(null)
  const [filters, setFilters] = useState<ActiveFilters>({
    withoutTag: false,
    withFile: false,
    withLink: false,
    hasTodo: false,
  })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [sidebarCollapsed, setSidebarCollapsed] = useState(() => localStorage.getItem('blinko-sidebar-collapsed') === '1')
  const [mobileSidebar, setMobileSidebar] = useState(false)
  const [theme, setTheme] = useState<'light' | 'dark'>(() => localStorage.getItem('blinko-theme') === 'dark' ? 'dark' : 'light')

  const [editing, setEditing] = useState<NoteResponse | null>(null)
  const [commentsFor, setCommentsFor] = useState<NoteResponse | null>(null)
  const [comments, setComments] = useState<CommentItem[]>([])
  const [commentText, setCommentText] = useState('')
  const [sharing, setSharing] = useState<NoteResponse | null>(null)
  const [shareUrl, setShareUrl] = useState('')
  const [settingsOpen, setSettingsOpen] = useState(false)
  const refreshSerial = useRef(0)

  useEffect(() => {
    document.documentElement.classList.toggle('dark', theme === 'dark')
    localStorage.setItem('blinko-theme', theme)
  }, [theme])

  useEffect(() => {
    localStorage.setItem('blinko-sidebar-collapsed', sidebarCollapsed ? '1' : '0')
  }, [sidebarCollapsed])

  useEffect(() => { void bootstrap() }, [])

  async function bootstrap() {
    try {
      const setup = await client.getSetupStatus()
      if (setup.needs_setup) {
        setScreen('setup')
        return
      }
      const token = getToken()
      if (!token) {
        setScreen('login')
        return
      }
      client.setToken(token)
      try {
        const profile = await client.getProfile()
        setUser(profile.user)
        setScreen('app')
        await refreshNotes('blinko', '')
      } catch {
        saveToken(undefined)
        client.setToken(undefined)
        setScreen('login')
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Backend unavailable')
      setScreen('login')
    }
  }

  async function authenticated(nextUser: AuthUser) {
    setUser(nextUser)
    setScreen('app')
    await refreshNotes('blinko', '')
  }

  function queryFor(targetView: ViewMode) {
    return {
      noteType: TYPE_FOR_VIEW[targetView],
      archived: targetView === 'archived',
      recycle: targetView === 'trash',
    }
  }

  async function refreshNotes(
    targetView = view,
    query = search,
    nextTagId = selectedTagId,
    nextFilters = filters,
  ) {
    const serial = ++refreshSerial.current
    setBusy(true)
    try {
      const options = queryFor(targetView)
      const [items, nextTags] = await Promise.all([
        listCardNotes({
          searchText: query.trim(),
          noteType: options.noteType,
          archived: options.archived,
          recycle: options.recycle,
          tagId: nextTagId,
          withoutTag: nextFilters.withoutTag,
          withFile: nextFilters.withFile,
          withLink: nextFilters.withLink,
          hasTodo: nextFilters.hasTodo,
        }),
        listTags(),
      ])
      if (serial !== refreshSerial.current) return
      items.sort((a, b) => Number(b.is_top) - Number(a.is_top) || b.updated_at_millis - a.updated_at_millis)
      setNotes(items)
      setTags(nextTags)
    } catch (cause) {
      if (serial === refreshSerial.current) {
        setError(cause instanceof Error ? cause.message : 'Failed to load notes')
      }
    } finally {
      if (serial === refreshSerial.current) setBusy(false)
    }
  }

  async function refreshTags() {
    const next = await listTags()
    const nextTagId = selectedTagId != null && next.some(tag => tag.id === selectedTagId)
      ? selectedTagId
      : null
    setSelectedTagId(nextTagId)
    await refreshNotes(view, search, nextTagId, filters)
  }

  async function switchView(next: ViewMode) {
    setAiOpen(false)
    setView(next)
    setSearch('')
    setMobileSidebar(false)
    await refreshNotes(next, '', selectedTagId, filters)
  }

  async function selectTag(tag: Tag) {
    setAiOpen(false)
    setSelectedTagId(tag.id)
    setMobileSidebar(false)
    await refreshNotes(view, search, tag.id, filters)
  }

  async function clearTagFilter() {
    setSelectedTagId(null)
    await refreshNotes(view, search, null, filters)
  }

  async function changeFilters(next: ActiveFilters) {
    setFilters(next)
    await refreshNotes(view, search, selectedTagId, next)
  }

  async function openEditor(note: NoteResponse) {
    setEditing(note)
  }

  async function handleEditorSaved(saved: NoteResponse, closeEditor = false) {
    if (closeEditor) setEditing(null)
    const targetView: ViewMode = saved.note_type === 1 ? 'notes' : saved.note_type === 2 ? 'todo' : 'blinko'
    setView(targetView)
    setSearch('')
    await refreshNotes(targetView, '')
  }

  async function trashOrDelete(note: NoteResponse) {
    try {
      if (view === 'trash') await client.deleteNote(note.id)
      else await client.trashNote(note.id)
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Delete failed')
    }
  }

  async function toggleArchive(note: NoteResponse) {
    try {
      if (note.is_recycle) await restoreNote(note.id)
      else await archiveNote(note.id, !note.is_archived)
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Archive update failed')
    }
  }

  async function convertCardType(note: NoteResponse) {
    if (note.note_type === 2) return
    try {
      await convertNoteType(note.id, note.note_type === 1 ? 0 : 1)
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Type conversion failed')
    }
  }

  async function permanentlyDelete(note: NoteResponse) {
    try {
      await client.deleteNote(note.id)
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Delete failed')
    }
  }

  async function togglePin(note: NoteResponse) {
    try {
      await pinNote(note.id, !note.is_top)
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Pin update failed')
    }
  }

  async function restore(note: NoteResponse) {
    try {
      await restoreNote(note.id)
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Restore failed')
    }
  }

  async function openComments(note: NoteResponse) {
    setCommentsFor(note)
    setCommentText('')
    try {
      setComments(await listComments(note.id))
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Failed to load comments')
    }
  }

  async function postComment() {
    if (!commentsFor || !commentText.trim()) return
    try {
      await addComment(commentsFor.id, commentText.trim())
      setCommentText('')
      setComments(await listComments(commentsFor.id))
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Comment failed')
    }
  }

  async function openShare(note: NoteResponse) {
    setSharing(note)
    try {
      const detail = await noteDetail(note.id)
      setShareUrl(detail.note.share_encrypted_url ? `${location.origin}/share/${detail.note.share_encrypted_url}` : '')
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Failed to load share state')
    }
  }

  async function enableShare() {
    if (!sharing) return
    try {
      const shared = await shareNote(sharing.id)
      setShareUrl(`${location.origin}/share/${shared.share_encrypted_url}`)
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Share failed')
    }
  }

  async function disableShare() {
    if (!sharing) return
    try {
      await cancelShare(sharing.id)
      setShareUrl('')
      await refreshNotes(view, search)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Cancel share failed')
    }
  }

  function logout() {
    setClientToken(undefined)
    setUser(null)
    setNotes([])
    setScreen('login')
  }

  const title = aiOpen ? 'AI assistant' : NAV_ITEMS.find(item => item.key === view)?.label ?? 'Blinko'
  const breakpoints = useMemo(() => ({ default: 3, 1280: 2, 860: 1 }), [])
  const showComposer = view !== 'archived' && view !== 'trash'

  if (screen === 'loading') return <main className="loading-page"><div className="logo-box"><Icon icon="basil:lightning-solid" /></div><span>Loading Blinko…</span></main>
  if (screen === 'setup') return <AuthScreen setup onAuthenticated={authenticated} />
  if (screen === 'login') return <AuthScreen setup={false} onAuthenticated={authenticated} />

  return (
    <main className={'blinko-shell' + (sidebarCollapsed ? ' sidebar-collapsed' : '')}>
      {error && <ErrorBanner error={error} onClose={() => setError('')} />}

      <aside className={'upstream-sidebar' + (mobileSidebar ? ' mobile-open' : '')}>
        <div className="sidebar-user">
          <div className="avatar">{(user?.nickname || user?.name || 'B').slice(0, 1).toUpperCase()}</div>
          {!sidebarCollapsed && (
            <div className="user-copy">
              <strong>{user?.nickname || user?.name}</strong>
              <span>{user?.role}</span>
            </div>
          )}
          <button className="ghost-icon sidebar-collapse" onClick={() => setSidebarCollapsed(value => !value)}>
            <Icon icon={sidebarCollapsed ? 'mdi:chevron-right' : 'mdi:chevron-left'} />
          </button>
        </div>

        <nav className="sidebar-nav">
          {NAV_ITEMS.filter(item => item.key !== 'trash').map(item => (
            <button
              key={item.key}
              data-testid={'nav-' + item.key}
              className={!aiOpen && view === item.key ? 'active' : ''}
              onClick={() => void switchView(item.key)}
              title={item.label}
            >
              <Icon icon={item.icon} />
              {!sidebarCollapsed && <span>{item.label}</span>}
            </button>
          ))}
          <button data-testid="nav-ai" className={aiOpen ? 'active' : ''} onClick={() => { setAiOpen(true); setMobileSidebar(false) }} title="AI assistant">
            <Icon icon="solar:magic-stick-3-linear" />
            {!sidebarCollapsed && <span>AI assistant</span>}
          </button>
        </nav>

        {!sidebarCollapsed && tags.length > 0 && (
          <div className="sidebar-tags">
            <TagListPanel
              tags={tags}
              selectedTagId={selectedTagId}
              onSelect={tag => void selectTag(tag)}
              onClear={() => void clearTagFilter()}
              onRefresh={refreshTags}
            />
          </div>
        )}

        <div className="sidebar-bottom">
          <button onClick={() => void switchView('trash')} className={view === 'trash' ? 'active' : ''} title="Trash">
            <Icon icon="hugeicons:delete-02" />
            {!sidebarCollapsed && <span>Trash</span>}
          </button>
          <button onClick={() => setSettingsOpen(true)} title="Settings">
            <Icon icon="hugeicons:settings-01" />
            {!sidebarCollapsed && <span>Settings</span>}
          </button>
          <button onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')} title="Theme">
            <Icon icon={theme === 'dark' ? 'solar:sun-2-linear' : 'solar:moon-linear'} />
            {!sidebarCollapsed && <span>{theme === 'dark' ? 'Light mode' : 'Dark mode'}</span>}
          </button>
          <button onClick={logout} title="Sign out">
            <Icon icon="solar:logout-2-linear" />
            {!sidebarCollapsed && <span>Sign out</span>}
          </button>
        </div>
        <div className="sidebar-halation" />
      </aside>

      {mobileSidebar && <button className="mobile-sidebar-backdrop" onClick={() => setMobileSidebar(false)} aria-label="Close navigation" />}

      <section className="upstream-main">
        <header className="upstream-header">
          <div className="header-left">
            <button className="ghost-icon mobile-menu" onClick={() => setMobileSidebar(true)}><Icon icon="solar:hamburger-menu-linear" /></button>
            <span className="title-mark" />
            <strong>{title}</strong>
            {!aiOpen && <button className="ghost-icon refresh-button" title="Refresh" onClick={() => void refreshNotes()}>
              <Icon icon={busy ? 'eos-icons:loading' : 'fluent:arrow-sync-12-filled'} />
            </button>}
          </div>
          <div className="header-actions">
            {!aiOpen && <label className="header-search">
              <Icon icon="lets-icons:search" />
              <input
                data-testid="search"
                placeholder="Search"
                value={search}
                onChange={e => setSearch(e.target.value)}
                onKeyDown={e => e.key === 'Enter' && void refreshNotes(view, search)}
              />
              {search && <button onClick={() => { setSearch(''); void refreshNotes(view, '') }}><Icon icon="ph:x-bold" /></button>}
            </label>}
            {!aiOpen && <SearchFilters filters={filters} onChange={next => void changeFilters(next)} />}
            <button className="ghost-icon" onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')} title="Toggle theme">
              <Icon icon={theme === 'dark' ? 'solar:sun-2-linear' : 'solar:moon-linear'} />
            </button>
          </div>
        </header>

        <div className="content-scroll">
          <div className="layout-container">
            <div className="main-purple-halation" />

            {aiOpen ? <AiWorkspace isAdmin={user?.role === 'superadmin'} onOpenNote={id => { client.getNote(id).then(openEditor).catch(() => setError('Unable to open source note')) }} /> : <>
            {showComposer && (
              <section className="composer-card p58-editor-host" data-testid="composer">
                <BlinkoEditor
                  mode="create"
                  defaultNoteType={(TYPE_FOR_VIEW[view] ?? 0) as 0 | 1 | 2}
                  tags={tags}
                  onSaved={saved => handleEditorSaved(saved)}
                />
              </section>
            )}

            {view === 'trash' && notes.length > 0 && (
              <div className="view-notice">
                <Icon icon="solar:trash-bin-trash-linear" />
                <span>Trash items can be restored or permanently deleted.</span>
              </div>
            )}

            {notes.length === 0 && !busy ? (
              <div className="empty-state large">
                <Icon icon="solar:notes-minimalistic-linear" />
                <h2>No notes found</h2>
                <p>{search ? 'Try a different search.' : 'Capture something above to get started.'}</p>
              </div>
            ) : (
              <Masonry breakpointCols={breakpoints} className="card-masonry-grid" columnClassName="card-masonry-grid_column">
                {notes.map(note => (
                  <div key={note.id}>
                    {view === 'trash' && (
                      <button className="restore-chip" onClick={() => void restore(note)}>
                        <Icon icon="solar:restart-bold" /> Restore
                      </button>
                    )}
                    <BlinkoCard
                      note={note}
                      onEdit={() => void openEditor(note)}
                      onTrash={() => void trashOrDelete(note)}
                      onDelete={() => void permanentlyDelete(note)}
                      onToggleTop={() => void togglePin(note)}
                      onToggleArchive={() => void toggleArchive(note)}
                      onConvert={() => void convertCardType(note)}
                      onShare={() => void openShare(note)}
                      onComments={() => void openComments(note)}
                    />
                  </div>
                ))}
              </Masonry>
            )}
            </>}
          </div>
        </div>

        <nav className="mobile-bottom-nav">
          {NAV_ITEMS.slice(0, 3).map(item => (
            <button key={item.key} className={!aiOpen && view === item.key ? 'active' : ''} onClick={() => void switchView(item.key)}>
              <Icon icon={item.icon} />
              <span>{item.label}</span>
            </button>
          ))}
          <button className={aiOpen ? 'active' : ''} onClick={() => setAiOpen(true)} aria-label="AI assistant"><Icon icon="solar:magic-stick-3-linear" /><span>AI</span></button>
        </nav>
      </section>

      {settingsOpen && (
        <Modal title="Settings" onClose={() => setSettingsOpen(false)}>
          <div className="settings-grid">
            <section className="settings-section">
              <div className="settings-heading">
                <Icon icon="solar:palette-linear" />
                <div><strong>Appearance</strong><span>Local browser preferences</span></div>
              </div>
              <div className="segmented">
                <button className={theme === 'light' ? 'active' : ''} onClick={() => setTheme('light')}>
                  <Icon icon="solar:sun-2-linear" /> Light
                </button>
                <button className={theme === 'dark' ? 'active' : ''} onClick={() => setTheme('dark')}>
                  <Icon icon="solar:moon-linear" /> Dark
                </button>
              </div>
              <label className="settings-toggle">
                <span><strong>Compact sidebar</strong><small>Collapse navigation to icons</small></span>
                <input type="checkbox" checked={sidebarCollapsed} onChange={e => setSidebarCollapsed(e.target.checked)} />
              </label>
            </section>
            <section className="settings-section">
              <div className="settings-heading">
                <Icon icon="solar:user-linear" />
                <div><strong>Account</strong><span>Current local Blinko account</span></div>
              </div>
              <div className="account-setting">
                <div className="avatar">{(user?.nickname || user?.name || 'B').slice(0, 1).toUpperCase()}</div>
                <div><strong>{user?.nickname || user?.name}</strong><span>{user?.role}</span></div>
              </div>
            </section>
            <McpSettings />
            <McpClientSettings />
            <DataOperations superadmin={user?.role === 'superadmin'} />
            {user?.role === 'superadmin' && <JobStatus />}
            <section className="settings-section">
              <div className="settings-heading">
                <Icon icon="solar:server-square-linear" />
                <div><strong>Runtime</strong><span>Native / Docker</span></div>
              </div>
              <div className="runtime-note">
                AI, RAG, MCP connections and data operations are available. Plugins, analytics, OAuth/2FA and Tauri desktop integration are planned for later milestones.
              </div>
            </section>
          </div>
        </Modal>
      )}

      {editing && (
        <Modal title={`Edit · #${editing.id}`} onClose={() => setEditing(null)} wide>
          <div className="p58-edit-editor">
            <BlinkoEditor
              mode="edit"
              note={editing}
              tags={tags}
              onSaved={saved => handleEditorSaved(saved, true)}
            />
          </div>
        </Modal>
      )}

      {commentsFor && (
        <Modal title="Comments" onClose={() => setCommentsFor(null)}>
          <div className="comment-list">
            {comments.map(item => <div className="comment-row" key={item.id}>{item.content}</div>)}
            {comments.length === 0 && <div className="muted">No comments yet.</div>}
          </div>
          <InlineSubmit value={commentText} onChange={setCommentText} onSubmit={() => void postComment()} placeholder="Add comment…" />
        </Modal>
      )}

      {sharing && (
        <Modal title="Share" onClose={() => setSharing(null)}>
          {shareUrl ? (
            <div className="share-dialog">
              <div className="share-url-row">
                <input readOnly value={shareUrl} />
                <button className="secondary-action" onClick={() => navigator.clipboard?.writeText(shareUrl)}><Icon icon="solar:copy-linear" /> Copy</button>
              </div>
              <a href={shareUrl} target="_blank" rel="noreferrer">Open public page</a>
              <button className="danger-action" onClick={() => void disableShare()}>Disable public share</button>
            </div>
          ) : (
            <div className="share-dialog">
              <p>Create a public link for this note.</p>
              <button className="primary-action" onClick={() => void enableShare()}>Enable public share</button>
            </div>
          )}
        </Modal>
      )}
    </main>
  )
}

export default App
