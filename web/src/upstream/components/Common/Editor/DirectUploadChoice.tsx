import {useEffect,useState} from 'react';
import {observer} from 'mobx-react-lite';
import {currentToken} from '../../../../upstream-api/client';
export const DirectUploadChoice=observer(({store}:{store:{directUploadProfile:string}})=>{
 const[profiles,setProfiles]=useState<{id:string;bucket:string}[]>([]);
 useEffect(()=>{const controller=new AbortController();const token=currentToken();fetch('/api/v2/resources/upload-options',{headers:{Authorization:`Bearer ${token}`},signal:controller.signal}).then(r=>r.ok?r.json():{profiles:[]}).then(r=>setProfiles(r.profiles)).catch(()=>{});return()=>controller.abort();},[]);
 if(!profiles.length)return null;
 return <label className="text-sm">上传方式 <select aria-label="上传方式" value={store.directUploadProfile} onChange={e=>store.directUploadProfile=e.target.value}><option value="">服务端上传（默认）</option>{profiles.map(p=><option key={p.id} value={p.id}>浏览器直传：{p.id} / {p.bucket}</option>)}</select></label>;
});
