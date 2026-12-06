import {useEffect,useRef,useState} from 'react';
import {acquireImage,mediaScope} from './media';
export function useResourceUrl(path:string,enabled=true){
 const [,refresh]=useState(0);useEffect(()=>{const changed=()=>refresh(i=>i+1);window.addEventListener('blinko-media-scope-changed',changed);return()=>window.removeEventListener('blinko-media-scope-changed',changed);},[]);
 const [url,setUrl]=useState('');const [error,setError]=useState('');const scope=mediaScope();
 useEffect(()=>{let active=true;setUrl('');setError('');if(!path||!enabled)return;const lease=acquireImage(path);void lease.promise.then(value=>{if(active)setUrl(value)}).catch(e=>{if(active&&e.name!=='AbortError')setError(e.message)});return()=>{active=false;lease.release();}},[path,enabled,scope]);
 return {url,error};
}
export function useLazyResourceUrl(path:string){const ref=useRef<HTMLDivElement>(null);const [visible,setVisible]=useState(false);useEffect(()=>{if(!ref.current)return;if(typeof IntersectionObserver==='undefined'){setVisible(true);return;}const observer=new IntersectionObserver(entries=>{if(entries.some(e=>e.isIntersecting)){setVisible(true);observer.disconnect();}},{rootMargin:'200px'});observer.observe(ref.current);return()=>observer.disconnect();},[]);return {...useResourceUrl(path,visible),ref};}
