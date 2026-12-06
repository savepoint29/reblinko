import {Button} from '@heroui/react';
import type {AiCatalogProvider} from '../../../../generated';
export function NativeProviderEditor({provider:p,change,remove,secret,setSecret,clear,setClear}:{provider:AiCatalogProvider;change:(p:AiCatalogProvider)=>void;remove:()=>void;secret:string;setSecret:(s:string)=>void;clear:boolean;setClear:(v:boolean)=>void}){
 return <fieldset className="border border-divider rounded-xl p-3 flex flex-col gap-2 min-w-0" data-testid="ai-provider-editor"><legend>Provider: {p.name}</legend>
 <label>Provider name<input aria-label="Provider name" value={p.name} maxLength={100} required onChange={e=>change({...p,name:e.target.value})}/></label>
 <label><input type="checkbox" aria-label="Provider enabled" checked={p.enabled} onChange={e=>change({...p,enabled:e.target.checked})}/>Provider enabled</label>
 <label>AI API base URL<input aria-label="AI API base URL" value={p.base_url} required maxLength={2048} onChange={e=>change({...p,base_url:e.target.value})}/></label>
 <label>AI API key<input aria-label="AI API key" type="password" autoComplete="new-password" value={secret} disabled={clear} placeholder={p.has_api_key?'Stored — leave blank to keep':'Optional for local providers'} maxLength={8192} onChange={e=>setSecret(e.target.value)}/></label>
 <label><input type="checkbox" checked={clear} onChange={e=>setClear(e.target.checked)}/>Clear stored key</label>
 <label>Timeout (milliseconds)<input aria-label="AI timeout milliseconds" type="number" min={1000} max={3600000} value={p.timeout_ms} onChange={e=>change({...p,timeout_ms:Number(e.target.value)})}/></label>
 <Button type="button" size="sm" onPress={remove}>Remove provider</Button></fieldset>;
}
