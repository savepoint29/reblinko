import {useState} from 'react';
import {Button} from '@heroui/react';
import {currentToken} from '../../../upstream-api/client';
type Delivery={enabled:boolean;url:string|null};
export function PublicDeliveryControl({id}:{id:number}){
 const [delivery,setDelivery]=useState<Delivery>();const[busy,setBusy]=useState(false);const[error,setError]=useState('');
 async function load(enabled?:boolean){setBusy(true);setError('');try{const token=currentToken();const response=await fetch(`/api/v2/resources/${id}/public-delivery`,{method:enabled===undefined?'GET':'PUT',headers:{Authorization:`Bearer ${token}`,'Content-Type':'application/json'},...(enabled===undefined?{}:{body:JSON.stringify({enabled})})});if(!response.ok)throw new Error(`Public delivery failed (${response.status}). Requires your ready resource, a configured CDN origin and a current unlimited passwordless public note.`);setDelivery(await response.json());}catch(e){setError(String(e));}finally{setBusy(false);}}
 return <div aria-label={`Public delivery ${id}`}>
  <Button isDisabled={busy} onPress={()=>load()}>Public delivery</Button>
  {delivery&&<><p>{delivery.enabled?'Explicit publication enabled':'Private delivery (default)'}</p><p>Enabling allows anonymous reads while an associated note has an unlimited passwordless public share. The CDN must revalidate every request. Existing Markdown remains unchanged.</p><Button isDisabled={busy} onPress={()=>load(!delivery.enabled)}>{delivery.enabled?'Revoke public delivery':'Enable public delivery'}</Button>{delivery.url&&<p><a href={delivery.url} target="_blank" rel="noreferrer">{delivery.url}</a></p>}{delivery.enabled&&!delivery.url&&<p>Public URL unavailable: sharing or profile is currently ineligible.</p>}</>}
  {error&&<p role="alert">{error}</p>}
 </div>;
}
