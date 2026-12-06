import {makeAutoObservable, runInAction} from 'mobx';
import {nativeClient} from '../../upstream-api/client';
import type {AiCatalogResponse,AiCatalogUpdate,AiModelsResponse} from '../../generated';
import {eventBus} from '@/lib/event';
// Only public metadata lives in this store. Password drafts stay in the mounted form.
export class NativeAiCatalogStore {
 sid='NativeAiCatalogStore';
 models:AiModelsResponse|null=null;
 admin:AiCatalogResponse|null=null;
 error='';
 generation=0;
 private token:string|null=null;
 private test:AbortController|null=null;
 private modelRequest=0;
 private adminRequest=0;
 constructor(){
  try{this.token=JSON.parse(localStorage.getItem('blinkoToken')??'null')?.token??null;}catch{}
  makeAutoObservable(this,{token:false,test:false,modelRequest:false,adminRequest:false} as any,{autoBind:true});
  eventBus.on('user:signout',this.reset);
  eventBus.on('user:token',this.handleToken);
 }
 handleToken(data:{token?:string}|null){const next=data?.token??null;if(next!==this.token){this.reset();this.token=next;}}
 reset(){this.generation++;this.modelRequest++;this.adminRequest++;this.test?.abort();this.test=null;this.models=null;this.admin=null;this.error='';}
 async loadModels(){
  const e=this.generation,r=++this.modelRequest;
  try{const value=await nativeClient().listAiModels();if(e===this.generation&&r===this.modelRequest)runInAction(()=>{this.models=value;this.error='';});}
  catch(error){if(e===this.generation&&r===this.modelRequest)runInAction(()=>{this.error=error instanceof Error?error.message:'Unable to load models';});}
 }
 async loadAdmin(){
  const e=this.generation,r=++this.adminRequest;
  const value=await nativeClient().getAiCatalog();
  if(e!==this.generation||r!==this.adminRequest)return null;
  runInAction(()=>{this.admin=value;});return value;
 }
 async saveAdmin(body:AiCatalogUpdate){
  const e=this.generation,r=++this.adminRequest;
  const value=await nativeClient().updateAiCatalog(body);
  if(e!==this.generation||r!==this.adminRequest)return null;
  runInAction(()=>{this.admin=value;});void this.loadModels();return value;
 }
 cancelTest(){this.test?.abort();this.test=null;}
 async testModel(id:string){
  this.test?.abort();const c=new AbortController();this.test=c;const e=this.generation;
  try{await nativeClient().testAiModel(id,c.signal);return e===this.generation&&!c.signal.aborted;}
  finally{if(this.test===c)this.test=null;}
 }
}
