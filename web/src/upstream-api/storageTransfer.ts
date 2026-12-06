import { currentToken } from './client';
export interface TransferItem { attachment_id:number; source_path:string; target_path:string; bytes:number; references:number }
export interface TransferPlan {owner:number; target_profile:string; target_identity:string; resources:number; bytes:number; references:number; items:TransferItem[]; completed:number[]}
export interface TransferStatus {id:number;state:string;attempts:number;max_attempts:number;plan:TransferPlan}
async function request<T>(path:string,body?:unknown):Promise<T> {
 const token=currentToken();
 const response=await fetch(`/api/v2/resources/transfers${path}`,{method:body?'POST':'GET',headers:{'Content-Type':'application/json',...(token?{Authorization:`Bearer ${token}`}:{})},...(body?{body:JSON.stringify(body)}:{})});
 if(!response.ok) throw new Error(`Resource transfer failed (${response.status})`);
 return response.json();
}
export const previewStorageTransfer=(ids:number[],target_profile:string)=>request<TransferPlan>('/preview',{ids,target_profile});
export const queueStorageTransfer=(ids:number[],target_profile:string)=>request<{id:number}>('',{ids,target_profile,confirm:true});
export const storageTransferStatus=(id:number)=>request<TransferStatus>(`/${id}`);

export const retryStorageTransfer=(id:number)=>request<{id:number}>(`/${id}/retry`,{confirm:true});
