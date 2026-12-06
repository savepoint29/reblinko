import {useEffect,useState,useRef} from 'react';
import {useNavigate} from 'react-router-dom';
import {nativeClient} from '../../upstream-api/client';
import {toUser} from '../../upstream-api/conversions';
import {eventBus} from '@/lib/event';
import type {OAuthExchange} from '../../generated';

// React may mount an effect twice. Share the single exchange without persisting it.
const exchanges=new Map<string,Promise<OAuthExchange>>();
export default function OAuthCallback(){
 const navigate=useNavigate();const [error,setError]=useState('');
 const [params]=useState(()=>new URLSearchParams(window.location.search));const started=useRef(false);
 useEffect(()=>{
  if(started.current)return;started.current=true;const code=params.get('code');
  // Remove the short-lived code before any subsequent navigation/referrer.
  window.history.replaceState(null,'','/oauth-callback');
  if(!code || params.has('error')){setError('Authorization was denied or expired. Please try signing in again.');return;}
  let pending=exchanges.get(code);
  if(!pending){pending=nativeClient().exchangeOAuth({code});exchanges.set(code,pending);}
  void pending.then(result=>{
   if(result.proof)sessionStorage.setItem('oauth_recent_proof',result.proof);
   else sessionStorage.removeItem('oauth_recent_proof');
   eventBus.emit('user:token',{token:result.token,user:toUser(result.user)});
   navigate(result.return_path,{replace:true});
  }).catch(()=>setError('Authorization was denied or expired. Please try signing in again.'))
   .finally(()=>{exchanges.delete(code)});
 },[navigate,params]);
 return <main className="p-8 text-center"><p role={error?'alert':'status'}>{error||'Completing sign-in…'}</p>{error&&<a href="/signin">Return to sign in</a>}</main>;
}
