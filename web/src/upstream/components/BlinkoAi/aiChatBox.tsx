import { observer } from 'mobx-react-lite';
import { RootStore } from '@/store';
import { NativeAiStore } from '@/store/nativeAiStore';
import { NativeAiMarkdown } from './NativeMarkdown';
import { Button } from '@heroui/react';
import { useEffect, useRef } from 'react';
import { nativeClient } from '../../../upstream-api/client';
import { useNavigate } from 'react-router-dom';
export type AssisantMessageMetadata = {
  notes?: unknown[];
};
export const BlinkoChatBox = observer(() => {
  const ai = RootStore.Get(NativeAiStore);
  const bottom = useRef<HTMLDivElement>(null);
  const navigate = useNavigate();
  useEffect(() => {
    bottom.current?.scrollIntoView({
      block: 'nearest'
    });
  }, [ai.messages.at(-1)?.content]);
  return <div className="w-full overflow-y-auto flex-1 px-2 md:px-8" data-testid="ai-messages">{ai.messages.map(m => <article key={m.id} className={`flex flex-col gap-2 my-4 ${m.role === 'user' ? 'items-end' : 'items-start'}`}><div className={m.role === 'user' ? 'max-w-[95%] rounded-2xl border border-divider p-3 bg-default-50' : 'w-full py-2'}>{m.reasoning && <details className="text-sm text-default-500 mb-2"><summary>Reasoning</summary><p className="whitespace-pre-wrap">{m.reasoning}</p></details>}<NativeAiMarkdown content={m.content} /></div>{m.role === 'assistant' && <><div className="text-xs text-default-500">{m.selection ? `${m.selection.provider_name} · ${m.selection.model_label} · ${m.selection.model} · ` : m.model ? `${m.model} · ${m.protocol ?? ''} · ` : ''}{m.status}{m.finish_reason && m.finish_reason !== 'stop' ? ` · ${m.finish_reason}` : ''}</div><div className="flex flex-wrap gap-2">{m.sources.map(s => <Button key={s.citation} size="sm" variant="flat" onPress={() => void nativeClient().getNote(s.note_id).then(() => navigate(`/detail?id=${s.note_id}`)).catch(() => ai.error = 'Source note is no longer available.')}>{s.citation}</Button>)}{m.content && <Button size="sm" variant="light" onPress={() => void navigator.clipboard.writeText(m.content).catch(() => ai.error = 'Copy failed. Select the text to copy it.')}>Copy</Button>}</div></>}</article>)}{ai.messageCursor && <Button onPress={() => void ai.moreMessages()}>More messages</Button>}<div ref={bottom} /></div>;
});
