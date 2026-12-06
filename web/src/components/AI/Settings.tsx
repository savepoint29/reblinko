import { BlinkoApiError } from '../../generated'
import { FormEvent, useEffect, useRef, useState } from 'react'
import { client } from '../../api'
import type { AiConfigResponse, AiConfigUpdate } from '../../generated'

function failure(cause: unknown): string {
  if (cause instanceof BlinkoApiError && cause.status === 403) return 'Only administrators can manage AI settings.'
  if (cause instanceof BlinkoApiError && cause.status === 400) return 'Check the provider URL, model and timeout.'
  if (cause instanceof BlinkoApiError && cause.status === 429) return 'Provider rate limit reached. Try again later.'
  if (cause instanceof BlinkoApiError && cause.status === 504) return 'The provider timed out.'
  return 'Unable to complete the request. Check your settings and try again.'
}
export function AiSettings() {
  const [config, setConfig] = useState<AiConfigResponse | null>(null)
  const [key, setKey] = useState('')
  const [clearKey, setClearKey] = useState(false)
  const [dirty, setDirty] = useState(false)
  const [busy, setBusy] = useState(false)
  const [testing, setTesting] = useState(false)
  const [message, setMessage] = useState('')
  const [error, setError] = useState('')
  const mounted = useRef(false)
  const active = useRef<AbortController | null>(null)
  useEffect(() => {
    mounted.current = true
    let live = true
    client.getAiConfig().then(value => { if (live) setConfig(value) }).catch(cause => { if (live) setError(failure(cause)) })
    return () => { live = false; mounted.current = false; active.current?.abort() }
  }, [])
  function change(patch: Partial<AiConfigResponse>) {
    setConfig(previous => previous ? { ...previous, ...patch } : previous); setDirty(true); setMessage('')
  }
  async function save(event: FormEvent) {
    event.preventDefault()
    if (!config || busy) return
    const body: AiConfigUpdate = { enabled: config.enabled, protocol: config.protocol, base_url: config.base_url, model: config.model, timeout_ms: config.timeout_ms, ...(clearKey ? { api_key: '' } : key ? { api_key: key } : {}) }
    setBusy(true); setError(''); setMessage('')
    try {
      const result = await client.updateAiConfig(body)
      if (mounted.current) { setConfig(result); setKey(''); setClearKey(false); setDirty(false); setMessage('Settings saved') }
    } catch (cause) { if (mounted.current) setError(failure(cause)) }
    finally { if (mounted.current) setBusy(false) }
  }
  async function test() {
    if (busy || dirty || !config?.model.trim()) return
    const controller = new AbortController(); active.current = controller
    setBusy(true); setTesting(true); setError(''); setMessage('Testing saved provider…')
    try {
      const result = await client.testAiProvider(controller.signal)
      if (mounted.current) setMessage(`Connection successful (${result.latency_ms} ms)`)
    } catch (cause) { if (mounted.current) { setMessage(''); if (controller.signal.aborted) setMessage('Test cancelled'); else setError(failure(cause)) } }
    finally { if (mounted.current) { setBusy(false); setTesting(false) }; active.current = null }
  }
  return <section className="ai-settings" data-testid="ai-settings">
    <h2>Provider settings</h2>
    {error && <p role="alert">{error}</p>}
    {!config ? !error && <p>Loading settings…</p> : <form onSubmit={save}>
      <label><input type="checkbox" checked={config.enabled} disabled={busy} onChange={event => change({ enabled: event.target.checked })} /> Enable AI</label>
      <label>Protocol<select value={config.protocol} disabled={busy}><option value="openai-compatible">OpenAI compatible</option></select></label>
      <label>API base URL<input type="url" required maxLength={2048} value={config.base_url} disabled={busy} onChange={event => change({ base_url: event.target.value })} /></label>
      <label>Model<input value={config.model} maxLength={512} required={config.enabled} disabled={busy} onChange={event => change({ model: event.target.value })} /></label>
      <label>API key<input type="password" autoComplete="new-password" value={key} disabled={busy || clearKey} maxLength={8192} placeholder={config.has_api_key ? 'Key stored — leave blank to keep' : 'Optional for local providers'} onChange={event => { setKey(event.target.value); setDirty(true) }} /></label>
      <label><input type="checkbox" checked={clearKey} disabled={busy} onChange={event => { setClearKey(event.target.checked); setDirty(true) }} /> Clear stored key</label>
      <label>Timeout (milliseconds)<input type="number" min={1000} max={3600000} step={1} required value={config.timeout_ms} disabled={busy} onChange={event => change({ timeout_ms: Number(event.target.value) })} /></label>
      <div className="ai-form-actions"><button className="primary-action" disabled={busy} type="submit">Save AI settings</button><button type="button" disabled={busy || dirty || !config.model.trim()} onClick={test}>Test connection</button>{testing && <button type="button" onClick={() => active.current?.abort()}>Cancel test</button>}</div>
      <p>Save changes before testing. Testing sends a short request and may use provider tokens.</p>
    </form>}
    {message && <p role="status">{message}</p>}
  </section>
}
