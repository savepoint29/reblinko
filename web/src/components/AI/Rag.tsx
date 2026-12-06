import { FormEvent, useEffect, useRef, useState } from 'react'
import ReactMarkdown from 'react-markdown'
import { client } from '../../api'
import type { BlinkoClient } from '../../generated'
import type { RagAnswerResponse, RagConfigResponse, RagStatusResponse } from '../../generated'
const failure = () => 'Unable to complete the request. Check the index and provider settings, then try again.'
export function RagPanel({ onOpenNote }: { onOpenNote?: (id: number) => void }) {
  const [query, setQuery] = useState(''), [error, setError] = useState(''), [busy, setBusy] = useState(false)
  const [result, setResult] = useState<RagAnswerResponse | null>(null)
  const active = useRef<AbortController | null>(null)
  useEffect(() => () => { active.current?.abort(); active.current = null }, [])
  function stop() { active.current?.abort(); active.current = null; setBusy(false) }
  async function submit(event: FormEvent) {
    event.preventDefault(); if (!query.trim() || active.current) return
    const controller = new AbortController(); active.current = controller; setBusy(true); setError(''); setResult(null)
    try { const r = await client.answerRag({ query, top_k: 5 }, controller.signal); if (active.current === controller) setResult(r) }
    catch { if (active.current === controller) setError(failure()) }
    finally { if (active.current === controller) { active.current = null; setBusy(false) } }
  }
  return <section data-testid="rag-panel"><p>Ask questions using your indexed notes. Sources show the excerpts used for the answer.</p>
    <form className="ai-form" onSubmit={submit}><label htmlFor="rag-question">Question about your notes</label><textarea id="rag-question" value={query} maxLength={4000} disabled={busy} required onChange={e => setQuery(e.target.value)} />
      <div className="ai-form-actions"><button className="primary-action" disabled={busy || !query.trim()}>Ask your notes</button>{busy && <button type="button" onClick={stop}>Stop retrieval</button>}</div></form>
    {busy && <p role="status">Searching your notes and preparing an answer…</p>}{error && <p role="alert">{error}</p>}
    {result && <div data-testid="rag-result"><ReactMarkdown>{result.answer}</ReactMarkdown><h3>Sources</h3>{result.sources.length === 0 ? <p>No indexed notes matched.</p> : result.sources.map(s => <article key={s.citation}><button onClick={() => onOpenNote?.(s.note_id)} aria-label={`Open source ${s.citation}`}>{s.citation} · Note #{s.note_id}</button><p style={{ whiteSpace: 'pre-wrap' }}>{s.content}</p></article>)}</div>}
  </section>
}
export function RagSettings({apiClient=client}:{apiClient?:BlinkoClient}={}) {
  const client=apiClient
  const [config, setConfig] = useState<RagConfigResponse | null>(null), [status, setStatus] = useState<RagStatusResponse | null>(null)
  const [key, setKey] = useState(''), [clearKey, setClearKey] = useState(false), [dirty, setDirty] = useState(false), [busy, setBusy] = useState(false), [preview, setPreview] = useState(false), [error, setError] = useState(''), [message, setMessage] = useState('')
  const active = useRef<AbortController | null>(null)
  useEffect(() => {
    const controller = new AbortController(); active.current = controller
    Promise.all([client.getRagConfig(controller.signal), client.getRagStatus(controller.signal)]).then(([c, s]) => { if (!controller.signal.aborted) { setConfig(c); setStatus(s) } }).catch(() => { if (!controller.signal.aborted) setError(failure()) })
    return () => { controller.abort(); active.current = null }
  }, [])
  useEffect(() => {
    if (status?.state !== 'building') return
    const controller = active.current
    const timer = window.setInterval(() => { client.getRagStatus(controller?.signal).then(s => { if (controller && !controller.signal.aborted) setStatus(s) }).catch(() => {}) }, 3000)
    return () => window.clearInterval(timer)
  }, [status?.state])
  function change(patch: Partial<RagConfigResponse>) { setConfig(c => c ? { ...c, ...patch } : c); setDirty(true); setPreview(false) }
  async function run(action: 'save' | 'preview' | 'rebuild' | 'resume' | 'cancel' | 'refresh') {
    const controller = active.current
    if (!config || busy || !controller || controller.signal.aborted) return
    setBusy(true); setError(''); setMessage('')
    try {
      if (action === 'save') {
        const r = await client.updateRagConfig({ enabled: config.enabled, protocol: config.protocol, base_url: config.base_url, model: config.model, dimensions: config.dimensions, timeout_ms: config.timeout_ms, ...(clearKey ? { api_key: '' } : key ? { api_key: key } : {}) }, controller.signal)
        if (!controller.signal.aborted) { setConfig(r); setKey(''); setClearKey(false); setDirty(false); setPreview(false); setMessage('Embedding settings saved. Rebuild to activate the new model.') }
      } else if (action === 'rebuild') { await client.rebuildRag(controller.signal); if (!controller.signal.aborted) setPreview(false) }
      else if (action === 'resume') await client.resumeRag(controller.signal)
      else if (action === 'cancel') await client.cancelRag(controller.signal)
      const s = await client.getRagStatus(controller.signal)
      if (!controller.signal.aborted) { setStatus(s); if (action === 'preview') setPreview(true) }
    } catch { if (!controller.signal.aborted) setError(failure()) }
    finally { if (!controller.signal.aborted) setBusy(false) }
  }
  return <section className="ai-settings" data-testid="rag-settings"><h2>Embedding &amp; note index</h2><p>Embedding uses its own provider and key. Answers use the notes model selected in AI settings.</p>{error && <p role="alert">{error}</p>}
    {config && <form onSubmit={e => { e.preventDefault(); void run('save') }}>
      <label><input type="checkbox" checked={config.enabled} disabled={busy} onChange={e => change({ enabled: e.target.checked })} /> Enable note retrieval</label>
      <label>Embedding API base URL<input type="url" required maxLength={2048} value={config.base_url} disabled={busy} onChange={e => change({ base_url: e.target.value })} /></label>
      <label>Embedding model<input required={config.enabled} maxLength={512} value={config.model} disabled={busy} onChange={e => change({ model: e.target.value })} /></label>
      <label>Embedding dimensions<input type="number" min={1} max={2048} required value={config.dimensions} disabled={busy} onChange={e => change({ dimensions: Number(e.target.value) })} /></label>
      <label>Embedding API key<input type="password" autoComplete="new-password" maxLength={8192} value={key} disabled={busy || clearKey} placeholder={config.has_api_key ? 'Stored — leave blank to keep' : 'Optional for local providers'} onChange={e => { setKey(e.target.value); setDirty(true); setPreview(false) }} /></label>
      <label><input type="checkbox" checked={clearKey} disabled={busy} onChange={e => { setClearKey(e.target.checked); setDirty(true); setPreview(false) }} /> Clear embedding key</label>
      <label>Embedding timeout (milliseconds)<input type="number" min={1000} max={3600000} required value={config.timeout_ms} disabled={busy} onChange={e => change({ timeout_ms: Number(e.target.value) })} /></label><button className="primary-action" disabled={busy}>Save embedding settings</button>
    </form>}
    {status && <div role="status"><p>Index: {status.state} · Active model: {status.active_model ?? 'none'}</p><p>Indexed notes: {status.indexed_notes} / {status.total_notes} · Completed: {status.completed} · Remaining: {status.pending} · Failed: {status.failed}</p></div>}
    <div className="ai-form-actions"><button disabled={busy || dirty || !config?.enabled} onClick={() => void run('preview')}>Preview rebuild</button><button disabled={busy} onClick={() => void run('refresh')}>Refresh index status</button>{(status?.state === 'failed' || status?.state === 'building') && <button disabled={busy || dirty} onClick={() => void run('resume')}>Resume rebuild</button>}{status?.state === 'building' && <button disabled={busy} onClick={() => void run('cancel')}>Cancel rebuild</button>}</div>
    {preview && status && <div data-testid="rag-rebuild-preview"><p>Rebuild will send approximately {status.estimated_chunks} chunks from {status.total_notes} notes ({status.input_characters} characters) to {config?.model}. Provider charges may apply; token count and price depend on your provider. Retries can incur additional charges. The current index stays available until the new one is complete.</p><button className="primary-action" disabled={busy || dirty} onClick={() => void run('rebuild')}>Confirm index rebuild</button></div>}{message && <p role="status">{message}</p>}
  </section>
}
