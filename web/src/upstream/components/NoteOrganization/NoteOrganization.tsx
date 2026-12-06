import {useEffect,useState} from 'react';
import {observer} from 'mobx-react-lite';
import {Button} from '@heroui/react';
import {Link} from 'react-router-dom';
import {RootStore} from '@/store';
import {BlinkoStore} from '@/store/blinkoStore';
import {useOrganization} from './useOrganization';
export const NoteOrganization=observer(function NoteOrganization({noteId,content}:{noteId:number,content:string}){
 const {view,error,busy,run,refresh,catalog}=useOrganization(noteId,content);
 const s=view?.suggestion;
 const [tags,setTags]=useState<string[]>([]),[summary,setSummary]=useState(true),[model,setModel]=useState('');
 useEffect(()=>{setTags(s?.state==='ready'?[...(s.result?.tags??[])]:[]);setSummary(!!s?.result?.summary);},[s?.id,s?.version]);
 useEffect(()=>{setModel('');},[catalog.generation,noteId]);
 const pending=s?.state==='queued'||s?.state==='generating';
 const selected=new Set(tags);
 const footer=s?.tag_append_preview?.split(/\s+/).filter(t=>t.startsWith('#')&&selected.has(t.slice(1))).join(' ')??'';
 return <section data-testid="organization-panel" className="mt-4 border border-divider rounded-2xl p-4 space-y-3 min-w-0 break-words">
  <h2 className="font-semibold text-lg">AI 整理</h2><p className="text-sm text-default-500">正文会发送到所选 AI 服务生成建议，确认应用前不会改动笔记。<Link to="/settings?section=organization" className="text-primary ml-2">自动整理设置</Link></p>
  <label className="block">本次模型<select aria-label="整理模型" className="block w-full rounded border p-2 bg-background" disabled={busy||pending} value={model} onChange={e=>setModel(e.target.value)}><option value="">账号整理模型 / Writing 默认</option>{catalog.models?.models.map(m=><option key={m.id} value={m.id}>{m.provider_name} · {m.label}</option>)}</select></label>
  <div className="flex flex-wrap gap-2"><Button isDisabled={busy||pending} onPress={()=>void run(client=>client.generateNoteOrganization(noteId,{model_id:model||null}))}>{s?'重新生成':'生成建议'}</Button><Button variant="light" isDisabled={busy} onPress={()=>void refresh()}>刷新整理状态</Button></div>
  {s&&<><p>状态：<strong data-testid="organization-state">{s.state}</strong> · {s.origin==='automatic'?'自动生成':'手动生成'}</p><p className="text-xs text-default-500">{new Date(s.created_at_millis).toLocaleString()}{s.model&&` · ${s.model.provider_name} · ${s.model.model_label}`}</p></>}
  {s?.state==='unknown'&&<p role="alert">上次调用结果不确定，重新生成可能再次计费，请确认后操作。</p>}
  {s?.error&&<p role="alert" className="text-danger">{s.error}</p>}{error&&<p role="alert" className="text-danger">{error}</p>}
  {s?.state==='ready'&&s.result&&<fieldset disabled={busy} className="space-y-3"><legend>选择要应用的建议</legend><div className="flex flex-wrap gap-3">{s.result.tags.map(t=><label key={t} className="flex items-center gap-1"><input type="checkbox" checked={tags.includes(t)} onChange={e=>setTags(v=>e.target.checked?[...v,t]:v.filter(x=>x!==t))}/>{t}</label>)}</div>
   {!!s.result.summary&&<label className="block"><span className="flex items-center gap-2"><input type="checkbox" checked={summary} onChange={e=>setSummary(e.target.checked)}/>保存独立摘要</span><p className="whitespace-pre-wrap mt-2">{s.result.summary}</p></label>}
   {!!tags.length&&<><p className="text-sm">确认后将以下标签追加到正文末尾，不替换原文：</p><pre data-testid="organization-preview" className="whitespace-pre-wrap break-all rounded bg-default-100 p-2">{footer?'\n\n'+footer:'所选标签已存在，无需追加。'}</pre>{s.tag_append_preview===null&&<p role="alert">请先关闭正文中未完成的代码块，再重新生成标签建议。</p>}</>}
   <div className="flex flex-wrap gap-2"><Button color="primary" isDisabled={busy||(!tags.length&&!summary)||(tags.length>0&&s.tag_append_preview===null)} onPress={()=>void run(client=>client.applyNoteOrganization(noteId,s.id,{version:s.version,tags,summary})).then(v=>{if(v)void RootStore.Get(BlinkoStore).noteDetail.call({id:noteId});})}>应用所选建议</Button><Button isDisabled={busy} onPress={()=>void run(client=>client.rejectNoteOrganization(noteId,s.id,{version:s.version}))}>拒绝建议</Button></div>
  </fieldset>}
  {s?.state==='empty'&&<p>没有需要整理的内容。</p>}
  {view?.summary&&<div data-testid="organization-summary" className="border-t border-divider pt-3"><h3>已保存摘要{view.summary.stale?'（正文已变化，摘要已过期）':''}</h3><p className="whitespace-pre-wrap">{view.summary.content}</p></div>}
 </section>;
});
