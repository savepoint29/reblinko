import { useEffect, useState } from 'react'
import { client } from '../api'
import type { McpStatusResponse } from '../generated'

export function McpSettings() {
  const [status, setStatus] = useState<McpStatusResponse | null>(null)
  const [error, setError] = useState('')
  const [copied, setCopied] = useState(false)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    const controller = new AbortController()
    setError('')
    client.getMcpStatus(controller.signal).then(setStatus).catch(() => {
      if (!controller.signal.aborted) setError('Could not load MCP status. Check your connection and sign-in.')
    })
    return () => controller.abort()
  }, [attempt])
  const endpoint = status ? new URL(status.endpoint, window.location.origin).href : ''
  async function copyEndpoint() {
    try {
      await navigator.clipboard.writeText(endpoint)
      setCopied(true)
    } catch {
      setError('Copy is unavailable in this browser. Select the endpoint below to copy it.')
    }
  }
  return (
    <section className="settings-section mcp-settings" aria-label="MCP server">
      <div className="settings-heading">
        <div><strong>MCP server</strong><span>Connect an external AI assistant to your notes</span></div>
      </div>
      {error && <div role="alert">{error} <button onClick={() => setAttempt(value => value + 1)}>Retry</button></div>}
      {!status && !error && <p role="status">Loading MCP connection details…</p>}
      {status && <>
        <label>Streamable HTTP endpoint<input aria-label="MCP endpoint" readOnly value={endpoint} onFocus={event => event.target.select()} /></label>
        <button onClick={copyEndpoint}>{copied ? 'Endpoint copied' : 'Copy endpoint'}</button>
        <p>Use your Blinko API token in an <code>Authorization: Bearer</code> header. Your assistant can access only your own notes; token permissions still apply. Keep your token private.</p>
        <p>Supported tools: {status.tools.join(', ')}. Delete moves notes to the recycle bin.</p>
        <p>Existing clients can also use <code>{status.legacy_endpoint}</code>. Reconnect after a server restart or 30 minutes without activity.</p>
        <p className="muted">Legacy SSE, AI search and scheduled-task tools are not available yet. Configure remote MCP connections below.</p>
      </>}
    </section>
  )
}
