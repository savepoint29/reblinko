import {Button} from '@heroui/react';
import type {AiCatalogModel,AiCatalogProvider} from '../../../../generated';
export function NativeModelEditor({model:m,providers,change,remove,test,saved,busy}:{model:AiCatalogModel;providers:AiCatalogProvider[];change:(m:AiCatalogModel)=>void;remove:()=>void;test:()=>void;saved:boolean;busy:boolean}){
 return <fieldset className="border border-divider rounded-xl p-3 flex flex-col gap-2 min-w-0" data-testid="ai-model-editor"><legend>Model: {m.label}</legend>
 <label>Model label<input aria-label="Model label" required maxLength={100} value={m.label} onChange={e=>change({...m,label:e.target.value})}/></label>
 <label>Provider<select aria-label="Model provider" value={m.provider_id} onChange={e=>change({...m,provider_id:e.target.value})}><option value="">Choose provider</option>{!providers.some(p=>p.id===m.provider_id)&&<option value={m.provider_id} disabled>Provider removed — choose another</option>}{providers.map(p=><option key={p.id} value={p.id}>{p.name}</option>)}</select></label>
 <label>AI model<input aria-label="AI model" value={m.model} required={m.enabled} maxLength={512} onChange={e=>change({...m,model:e.target.value})}/></label>
 <label><input aria-label="Model enabled" type="checkbox" checked={m.enabled} onChange={e=>change({...m,enabled:e.target.checked})}/>Model enabled</label>
 {(['context_window','default_output_tokens','max_output_tokens'] as const).map(k=><label key={k}>{k.replaceAll('_',' ')}<input aria-label={k.replaceAll('_',' ')} type="number" min={k==='context_window'?4096:1} max={k==='context_window'?262144:16384} required value={m.budget[k]} onChange={e=>change({...m,budget:{...m.budget,[k]:Number(e.target.value)}})}/></label>)}
 <div className="flex flex-wrap gap-2"><Button type="button" size="sm" onPress={remove}>Remove model</Button><Button type="button" size="sm" isDisabled={!saved||busy} onPress={test}>Test saved model</Button></div></fieldset>;
}
