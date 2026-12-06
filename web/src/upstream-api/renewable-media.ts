/** One controller per HTML media element. URLs remain presentation-only. */
export class RenewableMedia {
 private request?:AbortController;private timer?:ReturnType<typeof setTimeout>;private disposed=false;private busy?:Promise<void>;private issued=0;private retried=false;private failed=false;private intendedPlaying=false;private internalPause=false;
 constructor(private element:HTMLMediaElement,private grant:(signal:AbortSignal)=>Promise<string>,private callbacks:{error?:(error:Error)=>void;loading?:(loading:boolean)=>void;ready?:()=>void}={},private clock={now:()=>Date.now(),set:(fn:()=>void,ms:number)=>setTimeout(fn,ms),clear:(timer:ReturnType<typeof setTimeout>)=>clearTimeout(timer)}){
  element.preload='none';element.addEventListener('play',this.onPlay);element.addEventListener('pause',this.onPause);element.addEventListener('error',this.onError);
 }
 private onPlay=()=>{this.intendedPlaying=true;this.arm();};
 private onPause=()=>{if(!this.internalPause)this.intendedPlaying=false;this.cancelTimer();};
 private onError=()=>{if(this.disposed||this.busy||this.failed)return;if(this.retried){this.fail(new Error('媒体播放失败，请重试'));return;}this.retried=true;void this.refresh(true,false).catch(()=>{});};
 private cancelTimer(){if(this.timer!==undefined){this.clock.clear(this.timer);this.timer=undefined;}}
 private arm(){this.cancelTimer();if(!this.disposed&&!this.failed&&!this.element.paused)this.timer=this.clock.set(()=>{if(!this.element.paused)void this.refresh(true,false).catch(()=>{});},Math.max(0,this.issued+270_000-this.clock.now()));}
 private fail(error:unknown){this.failed=true;this.cancelTimer();this.callbacks.error?.(error instanceof Error?error:new Error('媒体播放失败'));}
 start(){this.failed=false;this.retried=false;this.intendedPlaying=true;return this.refresh(false,true);}
 resume(){if(this.disposed)return Promise.reject(new DOMException('Disposed','AbortError'));const failed=this.failed;this.failed=false;this.retried=false;this.intendedPlaying=true;if(failed||this.clock.now()-this.issued>=270_000)return this.refresh(true,true);return this.element.play();}
 private refresh(preserve:boolean,forcePlay:boolean):Promise<void>{
  if(this.disposed)return Promise.reject(new DOMException('Disposed','AbortError'));if(this.busy)return this.busy;
  this.cancelTimer();if(forcePlay)this.intendedPlaying=true;const request=new AbortController();this.request=request;this.callbacks.loading?.(true);
  const operation=(async()=>{try{
   const url=await this.grant(request.signal);if(this.disposed||request.signal.aborted)throw new DOMException('Disposed','AbortError');
   const position=preserve?this.element.currentTime:0;
   this.internalPause=true;this.element.pause();
   await new Promise<void>((resolve,reject)=>{
    const clear=()=>{this.element.removeEventListener('loadedmetadata',loaded);this.element.removeEventListener('error',error);request.signal.removeEventListener('abort',abort);this.clock.clear(timeout);};
    const loaded=()=>{clear();resolve();};const error=()=>{clear();reject(new Error('媒体加载失败'));};const abort=()=>{clear();reject(new DOMException('Disposed','AbortError'));};
    const timeout=this.clock.set(()=>{clear();reject(new Error('媒体加载超时'));},15_000);
    this.element.addEventListener('loadedmetadata',loaded);this.element.addEventListener('error',error);request.signal.addEventListener('abort',abort,{once:true});this.element.src=url;this.element.load();
   });
   if(this.disposed||request.signal.aborted)throw new DOMException('Disposed','AbortError');
   this.internalPause=false;this.issued=this.clock.now();if(position>0)this.element.currentTime=position;
   if(this.intendedPlaying)await this.element.play();if(this.disposed||request.signal.aborted)throw new DOMException('Disposed','AbortError');this.callbacks.ready?.();
  }catch(error){if(!this.disposed)this.fail(error);throw error;}
  finally{this.internalPause=false;this.callbacks.loading?.(false);this.busy=undefined;if(!this.failed&&!this.disposed)this.arm();}})();
  this.busy=operation;return operation;
 }
 dispose(){if(this.disposed)return;this.disposed=true;this.cancelTimer();this.request?.abort();this.element.removeEventListener('play',this.onPlay);this.element.removeEventListener('pause',this.onPause);this.element.removeEventListener('error',this.onError);this.element.pause();this.element.removeAttribute('src');this.element.load();}
}
