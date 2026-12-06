import { BlinkoApiError } from '../../generated'
import { FormEvent, useEffect, useRef, useState } from 'react'
import { Icon } from '@iconify/react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { client } from '../../api'
import { AiSettings } from './Settings'
import { RagPanel, RagSettings } from './Rag'
import { consumeAiStream, type AiStreamEvent } from '../../ai-stream'
import type { AiChatMessage, AiUsageEvent, AiWriteStreamRequest } from '../../generated'

type Mode = 'chat' | 'write' | 'summary' | 'rag'
type Turn = AiChatMessage & { id: number; complete: boolean; reasoning?: string }
const ACTIONS: Array<[AiWriteStreamRequest['action'], string]> = [
  ['rewrite', 'Rewrite'], ['continue', 'Continue'], ['shorten', 'Shorten'],
  ['expand', 'Expand'], ['summarize', 'Summarize'], ['translate', 'Translate'],
]
function friendlyError(cause: unknown): string {
  const message = cause instanceof Error ? cause.message : 'AI request failed'
  if (cause instanceof BlinkoApiError && cause.status === 503) return 'AI is unavailable. Contact your administrator.'
  if (cause instanceof BlinkoApiError && cause.status === 401) return 'Your session has expired. Sign in again.'
  if (cause instanceof BlinkoApiError && cause.status === 429) return 'AI is busy. Please try again later.'
  if (cause instanceof BlinkoApiError && cause.status === 504) return 'AI took too long to respond. Please try again.'
  return message.startsWith('Blinko API request failed:') ? 'AI could not complete the request. Please try again.' : message
}
export function AiWorkspace({ isAdmin = false, onOpenNote }: { isAdmin?: boolean; onOpenNote?: (id: number) => void }) {
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [mode, setMode] = useState<Mode>('chat')
  const [input, setInput] = useState('')
  const [action, setAction] = useState<AiWriteStreamRequest['action']>('rewrite')
  const [language, setLanguage] = useState('English')
  const [turns, setTurns] = useState<Turn[]>([])
  const [output, setOutput] = useState('')
  const [reasoning, setReasoning] = useState('')
  const [usage, setUsage] = useState<AiUsageEvent | null>(null)
  const [busy, setBusy] = useState(false)
  const [status, setStatus] = useState('')
  const [error, setError] = useState('')
  const active = useRef<AbortController | null>(null)
  const serial = useRef(0)
  useEffect(() => () => { const controller = active.current; active.current = null; controller?.abort() }, [])
  function stop() {
    const controller = active.current; active.current = null; controller?.abort()
    setBusy(false); setStatus('Stopped — partial output was kept.')
  }
  function selectMode(next: Mode) {
    stop(); setMode(next); setInput(''); setOutput(''); setReasoning(''); setUsage(null); setError(''); setStatus('')
  }
  function clear() { stop(); setTurns([]); setOutput(''); setReasoning(''); setUsage(null); setError(''); setStatus('') }
  async function submit(event: FormEvent) {
    event.preventDefault()
    if (!input.trim() || active.current) return
    const controller = new AbortController(); active.current = controller
    const current = () => active.current === controller
    setBusy(true); setError(''); setUsage(null); setOutput(''); setReasoning(''); setStatus('Generating…')
    const id = ++serial.current
    const history = turns.filter(turn => turn.complete).map(({ role, content }) => ({ role, content }))
    if (mode === 'chat') {
      setTurns(previous => [...previous, { id: -id, role: 'user', content: input, complete: true }, { id, role: 'assistant', content: '', complete: false }])
      setInput('')
    }
    function onEvent(value: AiStreamEvent) {
      if (!current()) return
      if (value.type === 'delta' || value.type === 'reasoning') {
        if (mode === 'chat') setTurns(previous => previous.map(turn => turn.id !== id ? turn : value.type === 'delta'
          ? { ...turn, content: turn.content + value.data.text } : { ...turn, reasoning: (turn.reasoning ?? '') + value.data.text }))
        else if (value.type === 'delta') setOutput(previous => previous + value.data.text)
        else setReasoning(previous => previous + value.data.text)
      } else if (value.type === 'usage') setUsage(value.data)
      else if (value.type === 'done') {
        if (mode === 'chat') setTurns(previous => previous.map(turn => turn.id === id ? { ...turn, complete: true } : turn))
        setStatus(value.data.finish_reason === 'length' ? 'Finished — output limit reached.' : value.data.finish_reason === 'content_filter' ? 'Finished — some content was filtered.' : 'Finished')
      }
    }
    try {
      if (mode === 'summary') {
        const result = await client.summarizeAi({ text: input }, controller.signal)
        if (current()) { setOutput(result.text); setUsage(result.usage); setStatus(result.finish_reason === 'length' ? 'Finished — output limit reached.' : result.finish_reason === 'content_filter' ? 'Finished — some content was filtered.' : 'Finished') }
      } else {
        const response = mode === 'chat'
          ? await client.streamAiChat({ messages: [...history, { role: 'user', content: input }] }, controller.signal)
          : await client.streamAiWrite({ action, text: input, ...(action === 'translate' ? { target_language: language } : {}) }, controller.signal)
        await consumeAiStream(response, onEvent)
      }
    } catch (cause) {
      if (current()) { setError(friendlyError(cause)); setStatus('Incomplete') }
    } finally { if (current()) { active.current = null; setBusy(false) } }
  }
  const result = mode === 'chat' ? [...turns].reverse().find(turn => turn.role === 'assistant')?.content ?? '' : output
  async function copy() {
    try { await navigator.clipboard.writeText(result); setStatus('Copied') }
    catch { setError('Copy failed. Select and copy the text manually.') }
  }
  return (
    <section className="ai-workspace" data-testid="ai-workspace">
      <div className="ai-heading"><div><h1>AI assistant</h1><p>Chat, shape your writing, or summarize text.</p></div><button className="ghost-icon" onClick={clear} title="Clear AI session" aria-label="Clear AI session"><Icon icon="solar:trash-bin-trash-linear" /></button></div>
      {isAdmin && <button className="primary-action" onClick={() => { stop(); setSettingsOpen(value => !value) }} aria-expanded={settingsOpen}>AI settings</button>}
      {settingsOpen && <><AiSettings /><RagSettings /></>}
      <div className="ai-tabs" role="tablist" aria-label="AI tools">
        {([['chat', 'Chat'], ['write', 'Writing'], ['summary', 'Summary'], ['rag', 'Ask notes']] as const).map(([key, label]) => <button key={key} role="tab" aria-selected={mode === key} onClick={() => selectMode(key)}>{label}</button>)}
      </div>
      {mode === 'rag' && <RagPanel onOpenNote={onOpenNote} />}
      {mode === 'chat' && <p className="ai-session-hint">This chat stays on this page and is cleared when you leave.</p>}
      {mode === 'chat' && turns.length > 0 && <div className="ai-turns" data-testid="ai-chat-history">
        {turns.map(turn => <article key={turn.id} className={'ai-turn ' + turn.role}>
          <strong>{turn.role === 'user' ? 'You' : 'Assistant'}</strong>
          {turn.reasoning && <details><summary>Reasoning</summary><p>{turn.reasoning}</p></details>}
          <div className="ai-markdown"><ReactMarkdown remarkPlugins={[remarkGfm]}>{turn.content || (busy && turn.id === serial.current ? 'Generating…' : 'No output')}</ReactMarkdown></div>
          {turn.role === 'assistant' && !turn.complete && !busy && <small>Incomplete response</small>}
        </article>)}
      </div>}
      {mode !== 'rag' && <form onSubmit={submit} className="ai-form">
        {mode === 'write' && <div className="ai-writing-options"><label>Writing action<select aria-label="Writing action" value={action} onChange={event => setAction(event.target.value as AiWriteStreamRequest['action'])} disabled={busy}>{ACTIONS.map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select></label>
          {action === 'translate' && <label>Target language<input aria-label="Target language" value={language} maxLength={100} onChange={event => setLanguage(event.target.value)} disabled={busy} required /></label>}</div>}
        <label htmlFor="ai-input">{mode === 'chat' ? 'Message' : 'Source text'}</label>
        <textarea id="ai-input" data-testid="ai-input" value={input} onChange={event => setInput(event.target.value)} placeholder={mode === 'chat' ? 'Ask a question…' : 'Paste or write your text…'} disabled={busy} rows={mode === 'chat' ? 3 : 7} />
        <div className="ai-form-actions"><button className="primary-action" type="submit" disabled={busy || !input.trim()}>{mode === 'chat' ? 'Send' : mode === 'write' ? 'Generate' : 'Summarize'}</button>
          {busy && <button type="button" className="ai-stop" onClick={stop}>Stop generation</button>}
          {result && <button type="button" onClick={() => void copy()}>Copy result</button>}</div>
      </form>}
      {mode !== 'chat' && (output || reasoning) && <article className="ai-result" data-testid="ai-result">
        {reasoning && <details><summary>Reasoning</summary><p>{reasoning}</p></details>}
        <div className="ai-markdown"><ReactMarkdown remarkPlugins={[remarkGfm]}>{output}</ReactMarkdown></div>
      </article>}
      <div role="status" className="ai-status">{status}{usage && <span> · Tokens: {usage.input_tokens ?? '—'} in / {usage.output_tokens ?? '—'} out</span>}</div>
      {error && <div role="alert" className="ai-error">{error}</div>}
    </section>
  )
}
