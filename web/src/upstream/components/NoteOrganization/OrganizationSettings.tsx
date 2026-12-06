import {useEffect,useRef,useState} from 'react';
import {observer} from 'mobx-react-lite';
import {Button} from '@heroui/react';
import {RootStore} from '@/store';
import {NativeAiCatalogStore} from '@/store/nativeAiCatalogStore';
import {nativeClient} from '../../../upstream-api/client';
import type {OrganizationSettings as Settings} from '../../../generated';
export const OrganizationSettings=observer(function OrganizationSettings(){
 const catalog=RootStore.Get(NativeAiCatalogStore),generation=catalog.generation;
 const [draft,setDraft]=useState<Settings|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState(''),[message,setMessage]=useState('');
 const epoch=useRef(0);
 useEffect(()=>{const e=++epoch.current;setDraft(null);setBusy(false);setError('');setMessage('');void catalog.loadModels();void nativeClient().getOrganizationSettings().then(v=>{if(epoch.current===e&&catalog.generation===generation)setDraft(v);}).catch(err=>{if(epoch.current===e&&catalog.generation===generation)setError(String(err));});return()=>{epoch.current++;};},[catalog,generation]);
 async function save(){if(!draft||busy||generation!==catalog.generation)return;const e=epoch.current;setBusy(true);setError('');setMessage('');try{const next=await nativeClient().saveOrganizationSettings(draft);if(e===epoch.current&&generation===catalog.generation){setDraft(next);setMessage('已保存，立即生效。');}}catch(err){if(e===epoch.current&&generation===catalog.generation)setError(err instanceof Error?err.message:'保存失败，请刷新设置后重试。');}finally{if(e===epoch.current&&generation===catalog.generation)setBusy(false);}}
 return <section data-testid="organization-settings" className="border border-divider rounded-2xl p-4 space-y-4 min-w-0 break-words"><h2 className="text-xl font-semibold">笔记 AI 自动整理</h2><p>开启后，新建或修改正文会将笔记文本发送到配置的 AI 服务，可能产生费用。只生成建议，标签和摘要始终由你确认后应用。不会自动整理导入的历史笔记。</p>
 {draft&&<fieldset disabled={busy} className="space-y-4"><label className="flex items-center gap-2"><input type="checkbox" checked={draft.automatic} onChange={e=>setDraft({...draft,automatic:e.target.checked})}/>保存后自动生成整理建议</label><div className="flex flex-wrap gap-4"><label className="flex items-center gap-2"><input type="checkbox" checked={draft.tags} onChange={e=>setDraft({...draft,tags:e.target.checked})}/>标签建议</label><label className="flex items-center gap-2"><input type="checkbox" checked={draft.summary} onChange={e=>setDraft({...draft,summary:e.target.checked})}/>摘要建议</label></div><label className="block">整理模型<select aria-label="默认整理模型" className="block w-full border rounded p-2 bg-background" value={draft.model_id??''} onChange={e=>setDraft({...draft,model_id:e.target.value||null})}><option value="">Writing 默认模型</option>{catalog.models?.models.map(m=><option key={m.id} value={m.id}>{m.provider_name} · {m.label}</option>)}</select></label><p className="text-sm text-default-500">连续保存合并约 10 秒；每账号同时 1 次调用、最多 20 篇待处理笔记，每小时最多 60 次调用。限流或失败不影响保存笔记。</p><Button color="primary" isDisabled={busy||(!draft.tags&&!draft.summary)} onPress={()=>void save()}>保存整理设置</Button></fieldset>}
 {message&&<p role="status">{message}</p>}{error&&<p role="alert" className="text-danger">{error}</p>}</section>;
});
