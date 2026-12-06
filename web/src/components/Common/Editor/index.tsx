import { useEffect, useMemo, useRef, useState } from 'react'
import Vditor from 'vditor'
import 'vditor/dist/index.css'
import type { Tag } from '../../../api'
import { deleteEditorResource, uploadEditorFile } from '../../../api'
import type { EditorFile, NoteType, OnSendContentType, ViewMode } from './type'
import { ToolbarMobile, ToolbarPC } from './EditorToolbar'
import { useEditorDesktop, useEditorFullscreenLayout } from './hooks/useEditorParity'
import { FullScreenButton } from './Toolbar/FullScreenButton'
import { HashtagButton } from './Toolbar/HashtagButton'
import { NoteTypeButton } from './Toolbar/NoteTypeButton'
import { ReferenceButton } from './Toolbar/ReferenceButton'
import { ResourceReferenceButton } from './Toolbar/ResourceReferenceButton'
import { SendButton } from './Toolbar/SendButton'
import { UploadButtons } from './Toolbar/UploadButtons'
import { ViewModeButton } from './Toolbar/ViewModeButton'

type Props = {
  mode: 'create' | 'edit'
  content: string
  onChange: (content: string) => void
  onSend: (args: OnSendContentType) => Promise<void>
  noteType: NoteType
  onNoteTypeChange: (noteType: NoteType) => void
  tags: Tag[]
  originFiles?: EditorFile[]
  originReferences?: number[]
  currentNoteId?: number
  isSendLoading?: boolean
  minHeight?: number
}

export default function Editor({
  mode,
  content,
  onChange,
  onSend,
  noteType,
  onNoteTypeChange,
  tags,
  originFiles = [],
  originReferences = [],
  currentNoteId,
  isSendLoading,
  minHeight = 130,
}: Props) {
  const hostRef = useRef<HTMLDivElement>(null)
  const attachmentRef = useRef<HTMLDivElement>(null)
  const referenceRef = useRef<HTMLDivElement>(null)
  const footerRef = useRef<HTMLElement>(null)
  const editorRef = useRef<Vditor | null>(null)
  const onChangeRef = useRef(onChange)
  const onSendRef = useRef(onSend)
  const filesRef = useRef<EditorFile[]>(originFiles)
  const referencesRef = useRef<number[]>(originReferences)
  const noteTypeRef = useRef(noteType)
  const contentRef = useRef(content)
  const canSendRef = useRef(false)

  const [files, setFiles] = useState<EditorFile[]>(originFiles)
  const [references, setReferences] = useState<number[]>(originReferences)
  const [viewMode, setViewMode] = useState<ViewMode>(() => {
    const saved = localStorage.getItem('blinko-editor-view-mode') as ViewMode | null
    return saved || 'ir'
  })
  const [isFullscreen, setIsFullscreen] = useState(false)
  const [uploading, setUploading] = useState(0)
  const [sendError, setSendError] = useState('')
  const isDesktop = useEditorDesktop()

  onChangeRef.current = onChange
  onSendRef.current = onSend
  filesRef.current = files
  referencesRef.current = references
  noteTypeRef.current = noteType
  contentRef.current = content

  useEffect(() => {
    setFiles(originFiles)
  }, [currentNoteId, originFiles.length])

  useEffect(() => {
    setReferences(originReferences)
  }, [currentNoteId, originReferences.join(',')])

  useEffect(() => {
    localStorage.setItem('blinko-editor-view-mode', viewMode)
  }, [viewMode])

  const canSend = useMemo(
    () => uploading === 0 && (content.trim().length > 0 || files.length > 0),
    [uploading, content, files.length],
  )
  canSendRef.current = canSend

  async function performSend() {
    if (!canSendRef.current || isSendLoading) return
    setSendError('')
    try {
      await onSendRef.current({
        content: editorRef.current?.getValue() ?? contentRef.current,
        files: filesRef.current,
        noteType: noteTypeRef.current,
        references: referencesRef.current,
        metadata: null,
      })
      if (mode === 'create') {
        editorRef.current?.setValue('')
        setFiles([])
        setReferences([])
      }
    } catch (cause) {
      setSendError(cause instanceof Error ? cause.message : 'Save failed')
    }
  }

  useEffect(() => {
    if (!hostRef.current) return
    editorRef.current = null
    let disposed = false
    let ready = false

    const isDark = document.documentElement.classList.contains('dark')
    const actualMode = viewMode === 'raw' ? 'sv' : viewMode
    const editor = new Vditor(hostRef.current, {
      cdn: '/vendor/vditor',
      width: '100%',
      toolbar: isDesktop ? ToolbarPC : ToolbarMobile,
      mode: actualMode as 'ir' | 'sv' | 'wysiwyg',
      value: contentRef.current,
      minHeight,
      height: 'auto',
      theme: isDark ? 'dark' : 'classic',
      cache: { enable: false },
      counter: { enable: false },
      resize: { enable: false },
      outline: { enable: false, position: 'left' },
      toolbarConfig: { pin: false, hide: false },
      placeholder: 'I have a new idea…',
      tab: '\t',
      undoDelay: 20,
      preview: {
        delay: 20,
        hljs: {
          enable: true,
          style: isDark ? 'github-dark' : 'github',
          lineNumber: true,
        },
        math: { engine: 'MathJax' },
      },
      input: value => { if (!disposed) onChangeRef.current(value) },
      ctrlEnter: async () => {
        await performSend()
      },
      after: () => {
        ready = true
        if (disposed) { editor.destroy(); return }
        editorRef.current = editor
        editor.setValue(contentRef.current)

        const root = hostRef.current
        root?.classList.toggle('vditor-theme-dark', isDark)
        root?.classList.toggle('vditor-theme-light', !isDark)

        const preview = root?.querySelector('.vditor-preview') as HTMLElement | null
        if (preview) preview.style.display = viewMode === 'raw' ? 'none' : ''

        if (isDesktop) editor.focus()
      },
    })

    return () => {
      disposed = true
      if (ready) editor.destroy()
      if (editorRef.current === editor) editorRef.current = null
    }
  }, [viewMode, mode, currentNoteId, isDesktop, minHeight])

  useEffect(() => {
    const editor = editorRef.current
    if (!editor) return
    if (editor.getValue() !== content) editor.setValue(content, true)
  }, [content])

  useEditorFullscreenLayout({
    isFullscreen,
    viewMode,
    editorHostRef: hostRef,
    attachmentRef,
    referenceRef,
    footerRef,
  })

  function insertTag(tag: string) {
    const clean = tag.trim().replace(/^#/, '')
    if (!clean) return
    const editor = editorRef.current
    if (!editor) return
    const escaped = clean.replace(/[.*+?^$(){}|[\]\\]/g, '\\$&')
    const existing = new RegExp('(?:^|\\s)#' + escaped + '(?:\\s|$)')
    if (!existing.test(editor.getValue())) {
      editor.insertValue('#' + clean + ' ')
      onChangeRef.current(editor.getValue())
    }
    editor.focus()
  }

  async function uploadFiles(nextFiles: File[]) {
    if (!nextFiles.length) return
    setUploading(current => current + nextFiles.length)
    setSendError('')
    try {
      const uploaded = await Promise.all(nextFiles.map(uploadEditorFile))
      setFiles(current => [
        ...current,
        ...uploaded.map(item => ({ ...item, source: 'upload' as const })),
      ])
    } catch (cause) {
      setSendError(cause instanceof Error ? cause.message : 'Upload failed')
    } finally {
      setUploading(current => Math.max(0, current - nextFiles.length))
    }
  }

  async function removeFile(file: EditorFile) {
    if ((file.source === 'existing' || file.source === 'upload') && file.id) {
      try {
        await deleteEditorResource(file.id)
      } catch (cause) {
        setSendError(cause instanceof Error ? cause.message : 'Attachment removal failed')
        return
      }
    }
    setFiles(current => current.filter(item => item !== file))
  }

  useEffect(() => {
    const host = hostRef.current
    const panel = host?.closest('.modal-panel')
    const backdrop = host?.closest('.modal-backdrop')
    panel?.classList.toggle('editor-fullscreen-host', isFullscreen)
    backdrop?.classList.toggle('editor-fullscreen-backdrop', isFullscreen)
    return () => {
      panel?.classList.remove('editor-fullscreen-host')
      backdrop?.classList.remove('editor-fullscreen-backdrop')
    }
  }, [isFullscreen])

  return (
      <section
        className={'blinko-upstream-editor' + (isFullscreen ? ' fullscreen' : '')}
        data-testid={'blinko-editor-' + mode}
        data-view-mode={viewMode}
        data-fullscreen={isFullscreen ? 'true' : 'false'}
      >
        <div className="editor-vditor-frame">
          <div
            ref={hostRef}
            id={'vditor-' + mode}
            className="upstream-vditor migrated"
            data-testid="editor-surface"
          />
        </div>
  
        {files.length > 0 && (
          <div ref={attachmentRef} className="editor-attachment-strip attachment-container" data-testid="editor-attachments">
            {files.map(file => (
              <span key={(file.id ?? file.path) + ':' + file.name}>
                <span>{file.name}</span>
                <button type="button" title="Remove attachment" onClick={() => void removeFile(file)}>×</button>
              </span>
            ))}
          </div>
        )}
  
        {references.length > 0 && (
          <div ref={referenceRef} className="editor-reference-strip reference-container" data-testid="editor-references">
            {references.map(id => (
              <span key={id}>
                ↗ Note #{id}
                <button type="button" title="Remove reference" onClick={() => setReferences(value => value.filter(item => item !== id))}>×</button>
              </span>
            ))}
          </div>
        )}
  
        <footer ref={footerRef} className="editor-upstream-footer">
          <div className="editor-left-toolbar">
            <NoteTypeButton noteType={noteType} setNoteType={onNoteTypeChange} />
            <HashtagButton tags={tags} content={content} insertTag={insertTag} />
            <ReferenceButton references={references} onChange={setReferences} currentNoteId={currentNoteId} />
            <ResourceReferenceButton
              files={files}
              onAdd={file => setFiles(current => current.some(item => item.path === file.path) ? current : [...current, file])}
            />
            <UploadButtons onFileUpload={items => void uploadFiles(items)} disabled={uploading > 0} />
          </div>
  
          <div className="editor-right-toolbar">
            {sendError && <span className="editor-inline-error">{sendError}</span>}
            {uploading > 0 && <span className="editor-uploading">Uploading…</span>}
            {isDesktop && <FullScreenButton isFullscreen={isFullscreen} onClick={() => setIsFullscreen(value => !value)} />}
            <ViewModeButton viewMode={viewMode} onChange={setViewMode} />
            <SendButton canSend={canSend} isSendLoading={isSendLoading || uploading > 0} onSend={() => void performSend()} />
          </div>
        </footer>
      </section>
  
  )
}
