import {useEffect,useRef,useState} from 'react';
import {observer} from 'mobx-react-lite';
import {Button} from '@heroui/react';
import {RootStore} from '@/store';
import {NativeAiCatalogStore} from '@/store/nativeAiCatalogStore';
import {nativeClient} from '../../../../upstream-api/client';
import type {AiCatalogResponse,AiCatalogModel} from '../../../../generated';
import {RagSettings} from '../../../../components/AI/Rag';
import {NativeProviderEditor} from './NativeProviderEditor';
import {NativeModelEditor} from './NativeModelEditor';
import {NativeAiDefaults} from './NativeAiDefaults';
function draftModel(provider_id:string):AiCatalogModel{return {id:crypto.randomUUID(),provider_id,label:'Chat model',model:'',enabled:true,budget:{context_window:16000,default_output_tokens:2048,max_output_tokens:2048}};}
export const NativeAiSetting=observer(function NativeAiSetting(){
 const store=RootStore.Get(NativeAiCatalogStore);
 const [draft,setDraft]=useState<AiCatalogResponse|null>(null);
 const [keys,setKeys]=useState<Record<string,string>>({});
 const [clears,setClears]=useState<Record<string,boolean>>({});
 const [message,setMessage]=useState(''),[error,setError]=useState(''),[busy,setBusy]=useState(false);
 const active=useRef(false);
 const generation=store.generation;
 function adopt(c:AiCatalogResponse){
  const value=JSON.parse(JSON.stringify(c)) as AiCatalogResponse;
  if(value.providers.length===1&&!value.models.length){const m=draftModel(value.providers[0].id);value.models=[m];value.defaults={chat:m.id,writing:m.id,notes:m.id};}
  setDraft(value);setKeys({});setClears({});
 }
 async function reload(){const e=store.generation;setError('');setMessage('');try{const c=await store.loadAdmin();if(active.current&&e===store.generation&&c)adopt(c);}catch(err){if(active.current&&e===store.generation)setError(err instanceof Error?err.message:'Unable to load catalog');}}
 useEffect(()=>{active.current=true;setDraft(null);setKeys({});setClears({});setBusy(false);setMessage('');setError('');void reload();return()=>{active.current=false;store.cancelTest();};},[store,generation]);
 async function run(id?:string){
  if(!draft||busy)return;const e=store.generation;setBusy(true);setError('');setMessage('');
  try{
   if(id){if(await store.testModel(id)&&active.current&&e===store.generation)setMessage('AI connection successful. Tested saved model configuration.');}
   else{
    const saved=await store.saveAdmin({expected_revision:draft.revision,enabled:draft.enabled,models:draft.models,defaults:draft.defaults,providers:draft.providers.map(p=>({id:p.id,name:p.name,enabled:p.enabled,protocol:p.protocol,base_url:p.base_url,timeout_ms:p.timeout_ms,...(clears[p.id]?{api_key:''}:keys[p.id]?{api_key:keys[p.id]}:{})}))});
    if(active.current&&e===store.generation&&saved){adopt(saved);setMessage('AI configuration saved. New requests use this configuration.');}
   }
  }catch(err){if(active.current&&e===store.generation)setError(err instanceof Error?err.message:'AI configuration request failed');}
  finally{if(active.current&&e===store.generation)setBusy(false);}
 }
 return <div className="flex flex-col gap-6"><section className="border border-divider rounded-2xl p-4 flex flex-col gap-3 min-w-0"><h2 className="text-xl font-semibold">AI configuration</h2><p className="text-sm text-default-500">OpenAI-compatible providers and models. Chat, writing and notes have separate defaults. Embedding has its own configuration.</p>
 {draft&&<form className="flex flex-col gap-3 [&_label]:flex [&_label]:flex-wrap [&_label]:gap-2 [&_input:not([type=checkbox])]:w-full [&_input]:min-w-0 [&_input]:border [&_input]:rounded [&_input]:p-2 [&_input]:bg-transparent [&_select]:w-full [&_select]:border [&_select]:rounded [&_select]:p-2 [&_select]:bg-background" onSubmit={e=>{e.preventDefault();void run();}}>
 <fieldset disabled={busy} className="flex flex-col gap-3 min-w-0"><label><input aria-label="AI enabled" type="checkbox" checked={draft.enabled} onChange={e=>setDraft({...draft,enabled:e.target.checked})}/>Enable AI</label>
 <h3 className="font-semibold">Providers</h3>{draft.providers.map(p=><NativeProviderEditor key={p.id} provider={p} change={value=>setDraft({...draft,providers:draft.providers.map(x=>x.id===p.id?value:x)})} remove={()=>{setDraft({...draft,providers:draft.providers.filter(x=>x.id!==p.id)});setKeys(v=>{const next={...v};delete next[p.id];return next;});setClears(v=>{const next={...v};delete next[p.id];return next;});}} secret={keys[p.id]??''} setSecret={value=>setKeys({...keys,[p.id]:value})} clear={clears[p.id]??false} setClear={value=>{setClears({...clears,[p.id]:value});if(value)setKeys({...keys,[p.id]:''});}}/>) }
 <Button type="button" isDisabled={draft.providers.length>=32} onPress={()=>setDraft({...draft,providers:[...draft.providers,{id:crypto.randomUUID(),name:'New provider',enabled:true,protocol:'openai-compatible',base_url:'https://api.openai.com/v1',timeout_ms:30000,has_api_key:false}]})}>Add provider</Button>
 <h3 className="font-semibold">Models</h3>{draft.models.map(m=><NativeModelEditor key={m.id} model={m} providers={draft.providers} change={value=>setDraft({...draft,models:draft.models.map(x=>x.id===m.id?value:x)})} remove={()=>setDraft({...draft,models:draft.models.filter(x=>x.id!==m.id)})} test={()=>void run(m.id)} saved={!!store.admin?.models.some(x=>x.id===m.id)} busy={busy}/>)}
 <Button type="button" isDisabled={!draft.providers.length||draft.models.length>=128} onPress={()=>setDraft({...draft,models:[...draft.models,draftModel(draft.providers[0].id)]})}>Add model</Button>
 <NativeAiDefaults catalog={draft} change={defaults=>setDraft({...draft,defaults})}/>
 <p className="text-sm text-default-500">Tests use the last saved model, endpoint and key. Unsaved edits are not tested. Replace referenced defaults and models before removing a provider or model.</p>
 <div className="flex flex-wrap gap-2"><Button type="submit" color="primary" isDisabled={busy}>Save AI configuration</Button><Button type="button" isDisabled={busy||!store.admin?.defaults.chat} onPress={()=>void run(store.admin?.defaults.chat??undefined)}>Test AI connection</Button></div></fieldset>
 </form>}
 {message&&<p role="status">{message}</p>}{error&&<p role="alert" className="text-danger break-words">{error}</p>}<Button type="button" variant="light" isDisabled={busy} onPress={()=>void reload()}>Reload saved configuration</Button>
 </section><div className="border border-divider rounded-2xl p-4 [&_label]:flex [&_label]:flex-col [&_label]:gap-1 [&_label]:my-3 [&_input]:border [&_input]:rounded [&_input]:p-2 [&_input]:bg-transparent [&_button]:border [&_button]:rounded [&_button]:p-2 [&_button]:m-1"><RagSettings apiClient={nativeClient()}/></div></div>;
});
