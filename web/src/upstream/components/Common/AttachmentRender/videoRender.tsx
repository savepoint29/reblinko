import {useEffect,useRef,useState} from 'react';
import {renewableMedia} from '../../../../upstream-api/media';
export function VideoPlayback({path}:{path:string}){
 const [epoch,setEpoch]=useState(0);
 const ref=useRef<HTMLVideoElement>(null);const playback=useRef<ReturnType<typeof renewableMedia>>();const [ready,setReady]=useState(false);const [error,setError]=useState('');const [loading,setLoading]=useState(false);
 useEffect(()=>{setReady(false);setError('');if(!ref.current)return;const controller=renewableMedia(ref.current,path,{error:e=>{setError(e.message);setReady(false);},loading:setLoading,ready:()=>setReady(true)});playback.current=controller;const stop=()=>{setReady(false);setLoading(false);setEpoch(i=>i+1);};window.addEventListener('blinko-media-scope-changed',stop);return()=>{window.removeEventListener('blinko-media-scope-changed',stop);controller.dispose();};},[path,epoch]);
 return <div className="w-full">{!ready&&<button type="button" disabled={loading} onClick={()=>void playback.current?.start().catch(()=>{})}>{loading?'加载中…':'播放视频'}</button>}{error&&<span role="alert">{error}</span>}<video ref={ref} preload="none" playsInline controls onDoubleClick={e=>e.stopPropagation()} className="rounded-2xl w-full z-0 max-h-[150px]" /></div>;
}
