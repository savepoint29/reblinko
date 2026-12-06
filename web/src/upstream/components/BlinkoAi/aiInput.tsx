import { observer } from 'mobx-react-lite';
import { RootStore } from '@/store';
import { NativeAiStore } from '@/store/nativeAiStore';
import { NativeAiCatalogStore } from '@/store/nativeAiCatalogStore';
import { Textarea, Button } from '@heroui/react';
import { Icon } from '@/components/Common/Iconify/icons';
export const AiInput = observer(({
  className,
  onSubmit
}: {
  className?: string;
  onSubmit?: (s: string) => void;
  mode?: string;
  withoutOutline?: boolean;
}) => {
  const ai = RootStore.Get(NativeAiStore);
  const catalog = RootStore.Get(NativeAiCatalogStore);
  const available = !!catalog.models?.enabled && !!catalog.models.models.length;
  const missing = !!ai.modelId && !catalog.models?.models.some(m => m.id === ai.modelId);
  const canSend = available && !missing && !!ai.input.trim();
  return <form className={`w-full rounded-2xl border border-divider bg-background p-3 ${className ?? ''}`} onSubmit={e => {
    e.preventDefault();
    if (onSubmit) onSubmit(ai.input);else void ai.submit();
  }}><div className="flex flex-wrap items-center gap-2 mb-2"><label className="flex-1 min-w-0">Model<select aria-label="AI model selection" className="w-full border rounded p-2 bg-background" value={ai.modelId ?? ''} disabled={ai.busy || !available} onChange={e => ai.modelId = e.target.value || null}><option value="">Feature default{catalog.models?.defaults[ai.mode === 'notes' ? 'notes' : 'chat'] ? ` · ${catalog.models.models.find(m => m.id === catalog.models!.defaults[ai.mode === 'notes' ? 'notes' : 'chat'])?.label ?? ''}` : ''}</option>{missing && <option value={ai.modelId!} disabled>Selected model unavailable — choose another</option>}{catalog.models?.models.map(m => <option key={m.id} value={m.id}>{m.label} · {m.provider_name}</option>)}</select></label><Button type="button" size="sm" isDisabled={ai.busy} onPress={() => void catalog.loadModels()}>Refresh models</Button></div>{!available && <p role="status" className="text-sm">{catalog.error || 'No available AI models. Ask an administrator to configure AI.'}</p>}<Textarea aria-label="AI message" placeholder={ai.mode === 'notes' ? 'Ask your notes…' : 'Ask anything…'} value={ai.input} onValueChange={v => ai.input = v} maxLength={ai.mode === 'notes' ? 4000 : 16000} minRows={2} maxRows={6} isDisabled={ai.busy} onKeyDown={e => {
      if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
        e.preventDefault();
        void ai.submit();
      }
    }} /><div className="flex justify-between items-center gap-2 mt-2"><span className="text-xs text-default-500">{ai.mode === 'notes' ? 'Answers use your indexed notes.' : 'Text only · model selected per turn'}</span>{ai.busy ? <Button key="stop" type="button" aria-label="Stop generation" color="warning" onPress={() => void ai.stop()}>Stop</Button> : <Button key="send" type="button" onPress={() => {
        if (onSubmit) onSubmit(ai.input);else void ai.submit();
      }} aria-label="Send AI message" color="primary" isDisabled={!canSend} startContent={<Icon icon="hugeicons:sent" width={18} />}>Send</Button>}</div></form>;
});
