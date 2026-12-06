/** A pool belongs to exactly one authorization context; callers release leases. */
export class MediaPool {
 private entries=new Map<string,{refs:number;controller:AbortController;promise:Promise<string>;url?:string}>();
 private active=0;
 private queue:Array<()=>void>=[];
 constructor(private read:(path:string,signal:AbortSignal)=>Promise<Blob>,private limit=4){}
 acquire(path:string){
  let entry=this.entries.get(path);
  if(!entry){
   const controller=new AbortController();
   const current={refs:0,controller,promise:Promise.resolve(''),url:undefined as string|undefined};
   current.promise=new Promise<void>(resolve=>{this.queue.push(resolve);this.drain();}).then(async()=>{
    try{if(controller.signal.aborted)throw new DOMException('Released','AbortError');const blob=await this.read(path,controller.signal);if(controller.signal.aborted)throw new DOMException('Released','AbortError');return current.url=URL.createObjectURL(blob);}
    finally{this.active--;this.drain();}
   });
   entry=current;this.entries.set(path,entry);
  }
  entry.refs++;let released=false;const lease=entry;
  return {promise:entry.promise,release:()=>{if(released)return;released=true;if(--lease.refs===0){lease.controller.abort();if(lease.url)URL.revokeObjectURL(lease.url);if(this.entries.get(path)===lease)this.entries.delete(path);}}};
 }
 private drain(){while(this.active<this.limit&&this.queue.length){this.active++;this.queue.shift()!();}}
 clear(){for(const e of this.entries.values()){e.controller.abort();if(e.url){URL.revokeObjectURL(e.url);e.url=undefined;}}this.entries.clear();}
}
