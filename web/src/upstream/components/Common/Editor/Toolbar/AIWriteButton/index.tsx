import { useEffect, useRef, useState } from 'react';
import { Button, Input, Textarea, Popover, PopoverTrigger, PopoverContent } from '@heroui/react';
import { Icon } from '@/components/Common/Iconify/icons';
import { nativeClient } from '../../../../../../upstream-api/client';
import { consumeAiStream } from '../../../../../../ai-stream';
import { NativeAiMarkdown } from '@/components/BlinkoAi/NativeMarkdown';
import type { AiWriteStreamRequest, AiModelSelection } from '../../../../../../generated';
export const AIWriteButton = ({
  getContent,
  apply,
  ready
}: {
  getContent: () => string;
  apply: (s: string) => void;
  ready: boolean;
}) => {
  const [open, setOpen] = useState(false);
  const [source, setSource] = useState('');
  const [output, setOutput] = useState('');
  const [selection, setSelection] = useState<AiModelSelection | null>(null);
  const [action, setAction] = useState<AiWriteStreamRequest['action']>('rewrite');
  const [language, setLanguage] = useState('English');
  const [busy, setBusy] = useState(false);
  const [complete, setComplete] = useState(false);
  const [error, setError] = useState('');
  const active = useRef<AbortController | null>(null);
  const snapshot = useRef('');
  const generatedAction = useRef<AiWriteStreamRequest['action']>('rewrite');
  useEffect(() => () => active.current?.abort(), []);
  function close(value: boolean) {
    if (!value) {
      active.current?.abort();
      active.current = null;
      setBusy(false);
      setComplete(false);
      setSelection(null);
    } else {
      setSource(getContent());
      setOutput('');
      setError('');
      setComplete(false);
    }
    setOpen(value);
  }
  async function generate() {
    if (!source.trim() || busy) return;
    const controller = new AbortController();
    active.current = controller;
    snapshot.current = getContent();
    generatedAction.current = action;
    setOutput('');
    setSelection(null);
    setError('');
    setComplete(false);
    setBusy(true);
    try {
      if (action === 'summarize') {
        const result = await nativeClient().summarizeAi({
          text: source
        }, controller.signal);
        if (active.current === controller) {
          setOutput(result.text);
          setSelection(result.selection ?? null);
          setComplete(result.finish_reason === 'stop');
          if (result.finish_reason !== 'stop') setError('The summary is incomplete.');
        }
        return;
      }
      const response = await nativeClient().streamAiWrite({
        action,
        text: source,
        ...(action === 'translate' ? {
          target_language: language
        } : {})
      }, controller.signal);
      await consumeAiStream(response, e => {
        if (active.current !== controller) return;
        if (e.type === 'start') setSelection(e.data.selection ?? null);
        if (e.type === 'delta') setOutput(s => s + e.data.text);
        if (e.type === 'done') {
          if (e.data.finish_reason === 'stop') setComplete(true);else setError('The output is incomplete; copy it or generate again.');
        }
      });
    } catch (e) {
      if (!controller.signal.aborted) setError(e instanceof Error ? e.message : 'Writing failed');
    } finally {
      if (active.current === controller) {
        active.current = null;
        setBusy(false);
      }
    }
  }
  return <Popover shouldCloseOnBlur={false} isOpen={open} onOpenChange={close} placement="bottom-start"><PopoverTrigger><Button isDisabled={!ready} aria-label="AI writing" isIconOnly variant="light" size="sm"><Icon icon="hugeicons:quill-write-01" width={20} /></Button></PopoverTrigger><PopoverContent className="p-4 bg-background max-w-[95vw] w-[500px] max-h-[80vh] overflow-auto"><div className="flex flex-col gap-3 w-full"><h2 className="font-semibold">AI writing preview</h2><label>Action<select aria-label="AI writing action" className="bg-transparent border rounded p-2 ml-2" value={action} disabled={busy} onChange={e => {
            setAction(e.target.value as AiWriteStreamRequest['action']);
            setComplete(false);
          }}>{['rewrite', 'continue', 'shorten', 'expand', 'summarize', 'translate'].map(a => <option key={a} value={a}>{a}</option>)}</select></label>{action === 'translate' && <Input label="Target language" value={language} onValueChange={setLanguage} />}<Textarea aria-label="AI source text" value={source} onValueChange={v => {
          setSource(v);
          setComplete(false);
        }} maxLength={16000} minRows={3} isDisabled={busy} /><Button aria-label="Generate writing preview" onPress={() => void generate()} isDisabled={busy || !source.trim()}>Generate preview</Button>{selection && <p data-testid="ai-writing-model" className="text-xs text-default-500">{selection.provider_name} · {selection.model_label} · {selection.model}</p>}<div data-testid="ai-writing-preview"><NativeAiMarkdown content={output} /></div>{error && <p role="alert" className="text-danger">{error}</p>}<div className="flex flex-wrap gap-2"><Button color="success" aria-label="Apply writing preview" isDisabled={busy || !complete || !output} onPress={() => {
            if (getContent() !== snapshot.current) {
              setComplete(false);
              setError('Editor changed. Review the current text and generate a new preview.');
              return;
            }
            apply(generatedAction.current === 'continue' ? snapshot.current + '\n' + output : output);
            close(false);
          }}>Apply</Button>{busy && <Button onPress={() => {
            active.current?.abort();
            active.current = null;
            setBusy(false);
            setComplete(false);
          }}>Stop writing</Button>}<Button isDisabled={!output} onPress={() => void navigator.clipboard.writeText(output).catch(() => setError('Copy failed'))}>Copy</Button><Button onPress={() => close(false)}>Discard</Button></div></div></PopoverContent></Popover>;
};
