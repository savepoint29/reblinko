import { useEffect, useState } from 'react';
import { Button, Input, Select, SelectItem, Switch } from '@heroui/react';
import { nativeClient } from '../../../upstream-api/client';
import type { StorageConfigResponse, StorageProfileUpdate } from '../../../generated';
import { StorageManagementPanel } from '../BlinkoResource/StorageManagementPanel';
import { storageProbe, type StorageVendor, type AddressingStyle } from '../../../upstream-api/storage-management';
import { CollapsibleCard } from '../Common/CollapsibleCard';
type ProfileForm = StorageProfileUpdate & {vendor?: StorageVendor; addressing_style?: AddressingStyle};
const empty: ProfileForm = { id: '', endpoint: '', bucket: '', region: 'auto', upload_prefix: '', r2: true, vendor: 'r2', addressing_style: 'path' };
export function StorageSetting() {
  const [config, setConfig] = useState<StorageConfigResponse>();
  const [form, setForm] = useState(empty);
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const [busy, setBusy] = useState(false);
  const refresh = async () => setConfig(await nativeClient().getStorageConfig());
  useEffect(() => { const abort = new AbortController(); nativeClient().getStorageConfig().then(setConfig).catch(e => { if (!abort.signal.aborted) setError(String(e)); }); return () => abort.abort(); }, []);
  async function run(action: () => Promise<unknown>, success: string) {
    setBusy(true); setError(''); setMessage('');
    try { await action(); setForm(f => ({ ...f, access_key_id: undefined, secret_access_key: undefined })); await refresh(); setMessage(success); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }
  return <CollapsibleCard icon="tabler:database" title="Storage / S3 / R2">
    <div className="flex flex-col gap-3">
      <p>Profiles keep historical attachments on their original storage. Saved changes apply to new operations immediately; uploads already in progress finish with their original configuration.</p>
      <Select label="Upload destination" selectedKeys={[config?.default_profile ?? 'local']} isDisabled={busy || !config} onChange={e => run(() => nativeClient().setStorageDefault({ default_profile: e.target.value === 'local' ? null : e.target.value }), 'Saved. New uploads use this destination immediately.')}>
        {[<SelectItem key="local" textValue="Local files">Local files</SelectItem>, ...(config?.profiles ?? []).map(p => <SelectItem key={p.id} textValue={`${p.id} — ${p.bucket}`}>{p.id} — {p.bucket}</SelectItem>)]}
      </Select>
      <p role="note">保存后立即用于新上传，无需重启；进行中的上传继续使用原配置，已有文件不会自动迁移。</p>
      {(config?.profiles ?? []).map(p => <div key={p.id} className="flex flex-wrap gap-2 items-center">
        <span>{p.id}: {p.endpoint} / {p.bucket} · credentials {p.has_credentials ? 'configured' : 'missing'}</span>
        <Button isDisabled={busy} onPress={() => { setForm({ id: p.id, endpoint: p.endpoint, bucket: p.bucket, region: p.region, upload_prefix: p.upload_prefix, r2: p.r2, vendor: (p as ProfileForm).vendor, addressing_style: (p as ProfileForm).addressing_style, public_cdn_origin:p.public_cdn_origin,direct_upload_enabled:p.direct_upload_enabled }); setMessage(''); }}>Edit</Button>
        <Button isDisabled={busy} onPress={() => run(async () => { const result = await storageProbe(p.id); if (!result.success) throw new Error(JSON.stringify(result.steps)); }, 'Diagnostic write, read, hash, Range and cleanup passed.')}>Test connection</Button>
      </div>)}
      {(['id', 'endpoint', 'bucket', 'region', 'upload_prefix'] as const).map(field => <Input key={field} label={field.replaceAll('_', ' ')} value={form[field]} onValueChange={value => setForm(f => ({ ...f, [field]: value }))} />)}
      <Select label="Vendor template" selectedKeys={[form.vendor ?? 'other']} onChange={e => { const vendor=e.target.value as StorageVendor; setForm(f=>({...f,vendor,region:vendor==='r2'?'auto':'us-east-1',r2:vendor==='r2',addressing_style:vendor==='aws'?'virtual':'path'})); }}>
        {(['aws','r2','minio','other'] as const).map(v=><SelectItem key={v}>{({aws:'AWS S3',r2:'Cloudflare R2',minio:'MinIO',other:'Other S3-Compatible'})[v]}</SelectItem>)}
      </Select>
      <Select label="Addressing style" selectedKeys={[form.addressing_style ?? 'path']} onChange={e=>setForm(f=>({...f,addressing_style:e.target.value as AddressingStyle}))}>
        <SelectItem key="path">Path-Style</SelectItem><SelectItem key="virtual">Virtual-Hosted-Style</SelectItem>
      </Select>
      <p>Endpoints: AWS https://s3.REGION.amazonaws.com · R2 https://ACCOUNT.r2.cloudflarestorage.com · MinIO your HTTPS origin.</p>
      <Input label="Public CDN origin (optional HTTPS reverse proxy)" value={form.public_cdn_origin ?? ''} onValueChange={value=>setForm(f=>({...f,public_cdn_origin:value||null}))}/>
      <p>Public delivery requires explicit file opt-in and an unlimited passwordless public note. Configure the CDN to revalidate every request; the bucket stays private.</p>
      <Switch isSelected={!!form.direct_upload_enabled} onValueChange={value=>setForm(f=>({...f,direct_upload_enabled:value}))}>Enable optional browser direct uploads</Switch>
      <Switch isSelected={form.r2} onValueChange={r2 => setForm(f => ({ ...f, r2 }))}>Cloudflare R2</Switch>
      <Input label="Access key ID (write only; blank keeps existing)" type="password" autoComplete="new-password" value={form.access_key_id ?? ''} onValueChange={value => setForm(f => ({ ...f, access_key_id: value || undefined }))} />
      <Input label="Secret access key (write only; blank keeps existing)" type="password" autoComplete="new-password" value={form.secret_access_key ?? ''} onValueChange={value => setForm(f => ({ ...f, secret_access_key: value || undefined }))} />
      <p>Use a new profile ID to change endpoint or bucket. Existing destination identities cannot be reassigned. Use “legacy” for imported /api/s3file/ paths; historical keys already include their prefix.</p>
      <Button isLoading={busy} onPress={() => run(() => nativeClient().updateStorageProfile(form), 'Profile saved. New operations use the saved configuration immediately.')}>Save profile</Button>
      <StorageManagementPanel />
      {error && <p role="alert">{error}</p>}{message && <p role="status">{message}</p>}
    </div>
  </CollapsibleCard>;
}
