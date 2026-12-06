import { RefObject, useEffect, useState } from 'react'
import type { ViewMode } from '../type'

export function useEditorDesktop() {
  const [isDesktop, setIsDesktop] = useState(() => window.matchMedia('(min-width: 768px)').matches)

  useEffect(() => {
    const query = window.matchMedia('(min-width: 768px)')
    const update = () => setIsDesktop(query.matches)
    query.addEventListener('change', update)
    return () => query.removeEventListener('change', update)
  }, [])

  return isDesktop
}

function activeReset(root: HTMLElement, mode: ViewMode) {
  if (mode === 'ir') return root.querySelector('.vditor-ir .vditor-reset') as HTMLElement | null
  if (mode === 'sv' || mode === 'raw') return root.querySelector('.vditor-sv .vditor-reset') as HTMLElement | null
  return root.querySelector('.vditor-wysiwyg .vditor-reset') as HTMLElement | null
}

export function useEditorFullscreenLayout({
  isFullscreen,
  viewMode,
  editorHostRef,
  attachmentRef,
  referenceRef,
  footerRef,
}: {
  isFullscreen: boolean
  viewMode: ViewMode
  editorHostRef: RefObject<HTMLDivElement | null>
  attachmentRef: RefObject<HTMLDivElement | null>
  referenceRef: RefObject<HTMLDivElement | null>
  footerRef: RefObject<HTMLElement | null>
}) {
  useEffect(() => {
    const host = editorHostRef.current
    if (!host) return

    const vditor = host.querySelector('.vditor') as HTMLElement | null
    if (!vditor) return

    const resetAllHeights = () => {
      host.querySelectorAll<HTMLElement>('.vditor-ir .vditor-reset, .vditor-sv .vditor-reset, .vditor-wysiwyg .vditor-reset')
        .forEach(element => {
          element.style.height = ''
          element.style.maxHeight = ''
        })
    }

    const adjust = () => {
      if (!isFullscreen) return
      requestAnimationFrame(() => {
        const reset = activeReset(host, viewMode)
        if (!reset) return
        const attachmentHeight = attachmentRef.current?.offsetHeight ?? 0
        const referenceHeight = referenceRef.current?.offsetHeight ?? 0
        const footerHeight = footerRef.current?.offsetHeight ?? 44
        const padding = 28
        const available = Math.max(180, window.innerHeight - attachmentHeight - referenceHeight - footerHeight - padding)
        reset.style.height = available + 'px'
        reset.style.maxHeight = available + 'px'
      })
    }

    if (!isFullscreen) {
      vditor.classList.remove('fullscreen-editor')
      document.body.style.overflow = ''
      resetAllHeights()
      return
    }

    document.body.style.overflow = 'hidden'
    vditor.classList.add('fullscreen-editor')
    adjust()

    const resizeObserver = new ResizeObserver(adjust)
    if (attachmentRef.current) resizeObserver.observe(attachmentRef.current)
    if (referenceRef.current) resizeObserver.observe(referenceRef.current)
    if (footerRef.current) resizeObserver.observe(footerRef.current)
    resizeObserver.observe(vditor)

    const mutationObserver = new MutationObserver(adjust)
    if (attachmentRef.current) mutationObserver.observe(attachmentRef.current, { childList: true, subtree: true })
    if (referenceRef.current) mutationObserver.observe(referenceRef.current, { childList: true, subtree: true })

    window.addEventListener('resize', adjust)

    return () => {
      resizeObserver.disconnect()
      mutationObserver.disconnect()
      window.removeEventListener('resize', adjust)
      vditor.classList.remove('fullscreen-editor')
      document.body.style.overflow = ''
      resetAllHeights()
    }
  }, [isFullscreen, viewMode, editorHostRef, attachmentRef, referenceRef, footerRef])
}
