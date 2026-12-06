import {useCallback,useEffect,useRef,useState} from 'react';
import {RootStore} from '@/store';
import {NativeAiCatalogStore} from '@/store/nativeAiCatalogStore';
import {nativeClient} from '../../../upstream-api/client';
import type {OrganizationView} from '../../../generated';
// Account generation is checked before dispatch and after every asynchronous boundary.
export function useOrganization(noteId:number,content:string){
 const catalog=RootStore.Get(NativeAiCatalogStore),generation=catalog.generation;
 const [view,setView]=useState<OrganizationView|null>(null),[error,setError]=useState(''),[busy,setBusy]=useState(false);
 const epoch=useRef(0),request=useRef(0);
 const valid=useCallback((e:number)=>epoch.current===e&&generation===catalog.generation,[catalog,generation]);
 const refresh=useCallback(async()=>{const e=epoch.current,r=++request.current;if(!valid(e))return;try{const next=await nativeClient().getNoteOrganization(noteId);if(valid(e)&&r===request.current){setView(next);}}catch(err){if(valid(e)&&r===request.current)setError(err instanceof Error?err.message:'Unable to load suggestions');}},[noteId,valid]);
 useEffect(()=>{epoch.current++;setView(null);setError('');setBusy(false);void catalog.loadModels();void refresh();return()=>{epoch.current++;request.current++;};},[generation,noteId,content,refresh,catalog]);
 useEffect(()=>{if(!['queued','generating'].includes(view?.suggestion?.state??''))return;const timer=setTimeout(()=>void refresh(),1000);return()=>clearTimeout(timer);},[view,refresh]);
 async function run(action:(client:ReturnType<typeof nativeClient>)=>Promise<OrganizationView>){
  const e=epoch.current;if(busy||!valid(e))return null;const r=++request.current,client=nativeClient();setBusy(true);setError('');
  try{const next=await action(client);if(valid(e)&&r===request.current){setView(next);return next;}}
  catch(err){if(valid(e)&&r===request.current){setError(err instanceof Error?err.message:'Request failed. Refresh before retrying.');void refresh();}}
  finally{if(valid(e))setBusy(false);}return null;
 }
 return {view,error,busy,run,refresh,catalog};
}
