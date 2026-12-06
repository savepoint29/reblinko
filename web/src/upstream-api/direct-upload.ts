import {currentToken,nativeClient} from './client';
export class DirectUploadError extends Error {constructor(message:string,public canFallback:boolean){super(message);}}
async function request(path:string,init?:RequestInit){const token=currentToken();return fetch(path,{...init,headers:{Authorization:`Bearer ${token}`,'Content-Type':'application/json'}});}
export async function directUploadFile(file:File,profile:string){
 let session:string|undefined;let completing=false;
 try{
  const initiated=await request('/api/v2/resources/direct-uploads',{method:'POST',body:JSON.stringify({name:file.name,size:file.size,content_type:file.type||'application/octet-stream',profile_id:profile,note_id:null})});
  if(!initiated.ok)throw new Error('grant');
  const grant=await initiated.json();session=grant.session_id;
  // Signed URLs and upload headers remain transient. Never forward app credentials.
  const uploaded=await fetch(grant.upload_url,{method:'PUT',headers:grant.headers,body:file,credentials:'omit',referrerPolicy:'no-referrer'});
  if(!uploaded.ok)throw new Error('put');
  completing=true;
  const finish=()=>request(`/api/v2/resources/direct-uploads/${session}/complete`,{method:'POST',body:'{}'});
  let completed:Response;try{completed=await finish();}catch{completed=await finish();}
  if(!completed.ok)throw new Error('complete');
  const result=await completed.json();const metadata=await request('/api/v2/resources/resolve?'+new URLSearchParams({path:result.path}));
  if(!metadata.ok)throw new Error('metadata');return await metadata.json() as Awaited<ReturnType<ReturnType<typeof nativeClient>['uploadResource']>>;
 }catch{
  let canFallback=!completing;
  if(session&&!completing){try{canFallback=(await request(`/api/v2/resources/direct-uploads/${session}`,{method:'DELETE'})).ok;}catch{canFallback=false;}}
  throw new DirectUploadError(completing?`直传确认未完成，请保留会话 ${session} 并重试确认；请勿重复上传。`:'直传失败，请检查存储 CORS、文件限制和配置。',canFallback);
 }
}
