import { useEffect, useState } from 'react';
import { Button, Input } from '@heroui/react';
import { previewStorageTransfer, queueStorageTransfer, storageTransferStatus, retryStorageTransfer, type TransferPlan, type TransferStatus } from '../../../upstream-api/storageTransfer';
export function StorageTransferPanel() {
 const [selection,setSelection]=useState('');
 const [target,setTarget]=useState('');
 const [preview,setPreview]=useState<TransferPlan>();
 const [status,setStatus]=useState<TransferStatus>();
 const [jobId,setJobId]=useState<number>();
 const [error,setError]=useState('');
 const [busy,setBusy]=useState(false);
 const ids=()=>selection.split(',').map(x=>Number(x.trim())).filter(x=>Number.isSafeInteger(x)&&x>0);
 useEffect(()=>{if(!jobId)return; let active=true; const poll=async()=>{try{const next=await storageTransferStatus(jobId);if(active)setStatus(next);}catch(e){if(active)setError(String(e));}};void poll();const timer=setInterval(poll,2000);return()=>{active=false;clearInterval(timer);};},[jobId]);
 const changed=()=>{setPreview(undefined);setError('');};
 return <section aria-label="Storage transfers" className="flex flex-col gap-2">
  <h3>Transfer resources to another storage profile</h3>
  <p>Administrator only. Select resources you own. Existing references and resource IDs remain valid.</p>
  <Input label="Resource IDs (comma separated)" value={selection} onValueChange={v=>{setSelection(v);changed();}}/>
  <Input label="Target profile ID (local for local files)" value={target} onValueChange={v=>{setTarget(v);changed();}}/>
  <Button isDisabled={busy||!selection||!target} onPress={async()=>{setBusy(true);setError('');try{setPreview(await previewStorageTransfer(ids(),target));}catch(e){setError(String(e));}finally{setBusy(false);}}}>Preview transfer</Button>
  {preview&&<><p>{preview.resources} resources, {preview.bytes} bytes, {preview.references} current note references. Target: {preview.target_profile}.</p>
   <p>Confirmed transfers copy and verify bytes before updating each resource location. Original locations remain available as internal aliases.</p>
   <Button color="warning" isDisabled={busy} onPress={async()=>{setBusy(true);setError('');try{const job=await queueStorageTransfer(ids(),target);setJobId(job.id);setPreview(undefined);}catch(e){setError(String(e));}finally{setBusy(false);}}}>Confirm and queue transfer</Button></>}
  {status&&<p role="status">Transfer {status.id}: {status.state}; {status.plan.completed.length}/{status.plan.resources} resources. Attempt {status.attempts}/{status.max_attempts}.</p>}
  {status?.state==='dead'&&<Button isDisabled={busy} onPress={async()=>{setBusy(true);setError('');try{await retryStorageTransfer(status.id);setStatus(await storageTransferStatus(status.id));}catch(e){setError(String(e));}finally{setBusy(false);}}}>Confirm retry of exhausted transfer</Button>}
  <Input label="Resume monitoring transfer job ID" type="number" onValueChange={v=>{const id=Number(v);if(Number.isSafeInteger(id)&&id>0)setJobId(id);}}/>
  {error&&<p role="alert">{error}</p>}
 </section>;
}
