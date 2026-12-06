import {useEffect,useState} from 'react';
import {observer} from 'mobx-react-lite';
import {RootStore} from '@/store';
import {UserStore} from '@/store/user';
import {eventBus} from '@/lib/event';
import {nativeClient} from '../../../upstream-api/client';
import {toUser} from '../../../upstream-api/conversions';
import type {OAuthProviderInput,OAuthProviderAdmin,OAuthProvider,OAuthIdentities} from '../../../generated';

const empty=():OAuthProviderInput=>({id:'',name:'',kind:'oidc',client_id:'',client_secret:'',issuer:'',enabled:true});
const field='block border rounded p-2 w-full bg-transparent';
const button='border rounded px-3 py-2 disabled:opacity-50';
export const SSOSetting=observer(()=>{
 const admin=RootStore.Get(UserStore).isSuperAdmin;
 const [providers,setProviders]=useState<OAuthProvider[]>([]);const [configs,setConfigs]=useState<OAuthProviderAdmin[]>([]);
 const [own,setOwn]=useState<OAuthIdentities>({has_password:false,identities:[]});
 const [form,setForm]=useState<OAuthProviderInput>(empty);const [editing,setEditing]=useState(false);
 const [password,setPassword]=useState('');const [newPassword,setNewPassword]=useState('');
 const [busy,setBusy]=useState(false);const [message,setMessage]=useState('');const [error,setError]=useState('');
 const [proof,setProof]=useState(()=>sessionStorage.getItem('oauth_recent_proof')||'');
 const refresh=async()=>{const api=nativeClient();const [p,o]=await Promise.all([api.listOAuthProviders(),api.listOAuthIdentities()]);setProviders(p);setOwn(o);if(admin)setConfigs(await api.listOAuthAdminProviders());};
 const run=async(work:()=>Promise<void>)=>{setBusy(true);setError('');setMessage('');try{await work()}catch(e){setError(e instanceof Error?e.message:'Operation failed. Please confirm your identity and try again.')}finally{setBusy(false)}};
 useEffect(()=>{void run(refresh)},[admin]);
 const remember=(p:string)=>{setProof(p);sessionStorage.setItem('oauth_recent_proof',p)};
 const start=async(id:string,mode:'link'|'confirm')=>{const result=await nativeClient().startOAuth(id,{mode,return_path:'/settings',proof:mode==='link'?proof:undefined});if(mode==='link')remember('');window.location.assign(result.authorization_url)};
 const change=(key:keyof OAuthProviderInput,value:string|boolean)=>setForm(v=>({...v,[key]:value}));
 return <section className="p-4 space-y-5 max-w-2xl">
  <h2 className="text-xl font-semibold">Connected accounts</h2>
  <p>Confirm your identity before connecting or removing an account or adding a local password. Confirmation lasts five minutes and is used once.</p>
  {error&&<p role="alert">{error}</p>}{message&&<p role="status">{message}</p>}
  {own.has_password&&<div className="space-y-2"><label>Current password<input className={field} type="password" autoComplete="current-password" value={password} onChange={e=>setPassword(e.target.value)}/></label>
   <button className={button} disabled={busy||!password} onClick={()=>void run(async()=>{const r=await nativeClient().confirmOAuthPassword({password});setPassword('');remember(r.proof);setMessage('Identity confirmed. Choose an action below.');})}>Confirm with password</button></div>}
  <ul>{own.identities.map(i=><li key={i.provider_id} className="py-2 space-x-2"><span>{i.name}{!i.enabled?' (disabled)':''}</span>
   <button className={button} disabled={busy||!i.can_confirm} onClick={()=>void run(()=>start(i.provider_id,'confirm'))}>Confirm with {i.name}</button>
   {i.enabled&&!i.can_confirm&&<p>GitHub cannot confirm recent authentication. Use your current local password or a linked OpenID Connect provider. If GitHub is your only login method, ask an administrator for local-password recovery before connecting, disconnecting, or adding a password.</p>}
   <button className={button} disabled={busy||!proof||(!own.has_password&&own.identities.filter(v=>v.enabled).length<=1&&i.enabled)} onClick={()=>void run(async()=>{await nativeClient().unlinkOAuthIdentity(i.provider_id,{proof});remember('');localStorage.removeItem('blinkoToken');window.location.assign('/signin');})}>Disconnect {i.name}</button></li>)}</ul>
  <div className="flex flex-wrap gap-2">{providers.filter(p=>!own.identities.some(i=>i.provider_id===p.id)).map(p=><button className={button} key={p.id} disabled={busy||!proof} onClick={()=>void run(()=>start(p.id,'link'))}>Connect {p.name}</button>)}</div>
  {!own.has_password&&<div className="space-y-2"><label>New local password<input className={field} type="password" autoComplete="new-password" minLength={8} value={newPassword} onChange={e=>setNewPassword(e.target.value)}/></label><button className={button} disabled={busy||!proof||newPassword.length<8} onClick={()=>void run(async()=>{const r=await nativeClient().bootstrapOAuthPassword({proof,password:newPassword});eventBus.emit('user:token',{token:r.token,user:toUser(r.user)});remember('');setNewPassword('');await refresh();setMessage('Local password added. Previous sessions have been revoked.');})}>Add local password</button></div>}
  {admin&&<section className="space-y-3 border-t pt-4"><h2 className="text-xl font-semibold">SSO providers</h2><p>GitHub, Google and OpenID Connect. Configure the callback shown by Test in your provider. Client identity and issuer are fixed after saving; use a new provider ID to change them.</p>
   <ul>{configs.map(c=><li key={c.id} className="py-2 space-x-2"><span>{c.name} ({c.enabled?'enabled':'disabled'})</span><button className={button} onClick={()=>{setForm({id:c.id,name:c.name,kind:c.kind,client_id:c.client_id,issuer:c.issuer,enabled:c.enabled,client_secret:''});setEditing(true)}}>Edit {c.name}</button><button className={button} disabled={busy} onClick={()=>void run(async()=>{const r=await nativeClient().testOAuthProvider(c.id);setMessage(`Provider configuration checked. Callback URL: ${r.callback_url}`)})}>Test {c.name}</button></li>)}</ul>
   <button className={button} onClick={()=>{setForm(empty());setEditing(false)}}>New provider</button>
   <label className="block">Provider ID<input className={field} value={form.id} disabled={editing} onChange={e=>change('id',e.target.value)} pattern="[A-Za-z0-9_-]+"/></label>
   <label className="block">Display name<input className={field} value={form.name} onChange={e=>change('name',e.target.value)}/></label>
   <label className="block">Protocol<select className={field} value={form.kind} disabled={editing} onChange={e=>change('kind',e.target.value)}><option value="github">GitHub</option><option value="google">Google</option><option value="oidc">OpenID Connect</option></select></label>
   {form.kind==='oidc'&&<label className="block">Issuer URL<input className={field} value={form.issuer||''} disabled={editing} onChange={e=>change('issuer',e.target.value)}/></label>}
   <label className="block">Client ID<input className={field} value={form.client_id} disabled={editing} onChange={e=>change('client_id',e.target.value)}/></label>
   <label className="block">Client secret<input className={field} type="password" autoComplete="new-password" value={form.client_secret||''} placeholder={editing?'Leave empty to keep the saved secret':''} onChange={e=>change('client_secret',e.target.value)}/></label>
   <label className="block"><input type="checkbox" checked={form.enabled} onChange={e=>change('enabled',e.target.checked)}/> Enabled</label>
   <button className={button} disabled={busy||!form.id||!form.name||!form.client_id} onClick={()=>void run(async()=>{const saved=await nativeClient().saveOAuthProvider(form.id,form);setForm({id:saved.id,name:saved.name,kind:saved.kind,client_id:saved.client_id,issuer:saved.issuer,enabled:saved.enabled,client_secret:''});setEditing(true);await refresh();setMessage('Provider saved.');})}>Save provider</button>
  </section>}
 </section>;
});
