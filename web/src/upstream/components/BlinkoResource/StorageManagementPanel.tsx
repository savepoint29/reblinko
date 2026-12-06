import { useState } from 'react';
import {StorageTransferPanel} from './StorageTransferPanel';
import {PublicDeliveryControl} from './PublicDeliveryControl';
import { Button, Input } from '@heroui/react';
import { cleanupStorageProbe, storageManagement, type StorageManagementReport } from '../../../upstream-api/storage-management';
export function StorageManagementPanel() {
 const [profile, setProfile] = useState('');
 const [report, setReport] = useState<StorageManagementReport>();
 const [error, setError] = useState('');
 const [busy, setBusy] = useState(false);
 async function load() { setBusy(true); setError(''); try { setReport(await storageManagement(profile || undefined)); } catch(e) { setError(String(e)); } finally { setBusy(false); } }
 return <section aria-label="Storage management" className="flex flex-col gap-2">
  <h3>Storage management (administrator)</h3>
  <Input label="Profile filter (blank for all, local for local files)" value={profile} onValueChange={setProfile}/>
  <Button isLoading={busy} onPress={load}>Generate read-only report</Button>
  {error && <p role="alert">{error}</p>}
  {report && <><p>{report.resources.length} catalog resources{report.truncated ? ' (more available; narrow the profile filter)' : ''}. No objects are deleted.</p>
   {!report.object_inventory_scanned && <p>Bucket inventory has not been scanned; unlisted objects cannot be classified as orphans.</p>}
   <div className="overflow-auto"><table><thead><tr>{['ID','Profile','Bucket / key','Bytes','Type','Created','Updated','Note','Association','State'].map(x=><th key={x}>{x}</th>)}</tr></thead><tbody>{report.resources.map(r=><tr key={r.id}><td>{r.id}</td><td>{r.profile}</td><td>{r.bucket ?? 'local'} / {r.key ?? r.path}</td><td>{r.size}</td><td>{r.type}</td><td>{r.created_at}</td><td>{r.updated_at}</td><td>{r.note_ids?.join(', ')||r.note_id||'None'}</td><td>{r.association}; {r.body_reference_count} body reference candidates</td><td>{r.storage_state}<PublicDeliveryControl id={r.id}/></td></tr>)}</tbody></table></div>
   {report.usage.map(u=><p key={u.profile}>{u.profile}: {u.count} files / {u.bytes} bytes in catalog</p>)}
   {report.inventory.map(i=><div key={i.profile}><p>{i.profile} inventory (bounded): {i.error ?? ''}</p>{i.objects?.map(o=><p key={o.key}>{o.bucket} / {o.key}: {o.size} bytes — {o.state}</p>)}</div>)}
   <p>Suspected orphans are advisory; completed relocation aliases and in-flight operations require review before any deletion.</p>
   <p>Pending or failed diagnostic cleanup: {report.failed_cleanup.length}</p>{report.failed_cleanup.map(p=><p key={p.id}>{p.profile}: {p.key} ({p.cleanup_state}) <Button isDisabled={busy} onPress={async()=>{ setBusy(true); try { const result=await cleanupStorageProbe(p.id); if(result.cleanup_state!=='complete') throw new Error('Cleanup failed'); await load(); } catch(e) { setError(String(e)); } finally { setBusy(false); } }}>Retry diagnostic cleanup</Button></p>)}
  </>}
 <StorageTransferPanel/>
 </section>;
}
